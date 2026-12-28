# Typhon effects engine

The effects engine is a renderer-independent, typed effect graph compiled only
when a visible effect instance exists. A frame with no visible effects keeps the
`LegacyScene` plan and the existing textured-quad renderer path.

## Trust model

There are three boundaries:

- internal Rust code builds and validates the typed effect IR;
- trusted local configuration defines named programs and may load bounded GLSL
  assets from an explicitly selected root;
- normal Wayland clients can request only the semantic
  `ext-background-effect-v1` blur interface. They cannot submit graphs, shader
  source, paths, texture handles, or GPU objects.

The private `astrea_effects_manager_v1` interface is advertised only with the
qualified background-effect capability. It accepts authenticated named
programs and typed values; every mutation is checked against the owning client,
the surface, the trusted registry, and the parameter schema.

Astrea also has a separate authenticated `astrea_background_effect_coverage_v1`
refinement for client-authored background blur. It keeps the public Wayland
contract intact: `ext-background-effect-v1` remains the interoperable blur
request and its integer `wl_region` remains the coarse work, damage, capture,
and visibility upper bound. The private refinement carries at most one
subpixel rounded rectangle and one triangle, is buffered until the associated
`wl_surface.commit`, and its analytic shape is evaluated at final composition. `EffectRegion`
continues to describe coarse work; renderer-independent `EffectCoverage`
describes continuous visual coverage. Coverage does not apply to automatic or
rule-assigned blur, does not broaden the public region, and does not provide
arbitrary paths or texture masks. See
[`wayland/ASTREA_BACKGROUND_EFFECT_COVERAGE_V1.md`](wayland/ASTREA_BACKGROUND_EFFECT_COVERAGE_V1.md)
for the protocol and lifecycle details.

The authenticated coverage protocol is version 5. Opacity is v2; v3 selects a fixed plain Dual Kawase depth (1-6, or 0 for global material); v4 adds rounded-rectangle Liquid Glass; v5 adjusts lens style. Refraction and highlights execute at final composition; input demand expands for sampling reach. The Gaussian/set_blur_kind changes were reverted. The current lens uses Snell-law refraction, rim-local lens/body shift, per-channel dispersion and a directional specular highlight (e18daee2); the input-demand footprint follows the sampling reach. The earlier monotonic/quadratic variants are historical. See the protocol guide for commit and clear semantics. No new hardware qualification is implied.

## Graph and rendering behavior

The initial production primitive is a region-local Dual Kawase backdrop blur.
Its capture is clipped to the effect dependency domain, its downsample levels
decrease geometrically, and its upsample levels reverse that topology. Radius,
scale, and pass count affect both the physical shader sampling and the derived
damage footprint.

After instance selection, the graph derives a bounded per-pass execution
demand by walking producer edges once in reverse pass order. Composite and
post-process sinks seed the walk; local stages propagate pointwise regions,
custom fragments use their declared footprint, and each Dual Kawase pass maps
its demanded output through the output/input texture dimensions, shader offset,
linear-filter support, and outward integer rounding. Regions are clipped to the
already allocated graph domains. A precise pass runs only its demanded output
rectangles, while invalid producer metadata or an unrepresentable region falls
back to full-domain execution for that effect instance's internal passes. Its
Composite or post-process sink remains constrained to `pass.damage` union the
validated output-influence region, so capture padding cannot become visible.
Pass traces distinguish precise demand, full internal conservative demand,
output-constrained conservative sinks, and conservative direct framebuffer
capture.

The graph also lowers these built-in stages:

`ColorMatrix`, `Tint`, `Noise`, `Mask`, and `Blend`.

Adjacent single-input local stages are fused in pairs in the canonical
`ColorMatrix -> Tint -> Noise` order. Fusion requires matching layout, damage,
anchor and parameter metadata, a single input consumer, and no checkpoint
reference to an elided pass. The optimizer retains the existing shader
boundary: it does not merge a third local stage, because doing so can remove
an additional RGBA16F quantization and sanitization boundary. The existing
terminal Kawase rewrite uses the same indexed fan-out and checkpoint proof.
Both rewrites use direct consumer checks for small graphs (up to 16 passes
and textures), lazily index larger graphs, preserve surviving pass IDs and compact
removed passes in one traversal; lifetime rebuilding uses checked direct
texture indices with a sparse-ID fallback. No new shader or native GPU
performance claim is introduced by this change. The test-only P4 optimizer
reference and CPU benchmark can be exercised with
`cargo test --lib benchmark_adaptive_fusion_optimizer -- --ignored --nocapture`.
Trusted custom fragment stages use a precompiled compositor-owned program and
are never compiled on the frame-critical path.

`BeforeSurface`, `ReplaceSurface`, `AfterSurface`, and `OutputPostProcess`
anchors are composed at their scene insertion points. Target-content capture is
distinct from backdrop capture and captures the requested target tree.

For checkpoint-dependent Replay `SceneCapture` passes, framebuffer shader-copy
is the production-preferred path when the current output is sampleable. The
existing execution planner falls back to framebuffer blit when no sampleable
output texture is available. This preference applies only to that eligible
checkpoint Replay case; other capture categories retain their existing planner
behavior.

Dependency-free Replay `SceneCapture` passes can also own persistent cache
entries while remaining on the Replay execution path. A new, stale, invalid,
or identity-changed entry receives a full-domain Replay capture. A consecutive
entry is reused without capture framebuffer work, clearing, command selection,
or Replay draws only when the existing causal model proves its source unchanged.
Changed or unproven sources receive a full-domain Replay refresh by default.
The opt-in regional Replay capture policy allows a consecutive, valid cache
to repair certified per-surface content damage. The proof requires the same
composition boundary, owner, dependency-free topology, command geometry,
and exact-nearest sampling for changed draws without presentation clips or
owners. It does not subtract opaque coverage; damage includes a one-pixel
halo, is clipped to the full snapped capture domain and disjointified before
clearing and replay. Unknown evidence, scaled changed draws, new or stale
cache identities, and Full Kawase diagnostics fall back to existing behavior.
A partial update invalidates the cache before drawing and publishes its serial
only after success. The cache validity contract covers all changed source
pixels, not just this frame's downstream repair.

With `TYPHON_EFFECT_ADAPTIVE_CAPTURE_COST=1`, certified nonempty repair
competes with full replay. Cold selection uses the disjoint repair area
plus a per-extra-region pixel-equivalent overhead (256 + 64 per candidate
command). These constants are heuristics, not measured hardware throughput.
The existing GPU timing path optionally learns host submission and GPU
durations from successful complete graph scopes. A bounded context-local
128-bucket history separates instance, domain, candidate count, canonical
mode, physical area bands and fragmentation bands. Four distinct recent
scopes for both choices are needed; expired (120 scope IDs), missing,
invalid or disjoint measurements cannot authorize a learned choice.
A learned override needs a 20% margin in the dominant host/GPU duration;
otherwise cold selection applies. No exploratory draws, new queries or
GPU waits. Zero-copy remains a causal proof, not a performance decision.
The model is opt-in and does not drive whole-frame scheduling.

Their validity serial and causal baseline
belong to the persistent Effects resource cache and follow the immediately
previous rendered cache state, including unpresented renders. Existing
dependency-bearing framebuffer checkpoint candidates retain admission priority
under the checkpoint soft budget.

### Frame-local shared captures

The optional shared-capture plan preserves logical graph IDs and checkpoint
edges. Selected dependency-free SceneCapture and SurfaceCapture passes can
share a physical RGBA8 capture only when their ordered source command indices,
visual group, anchor scope, source kind, output-encoded working space, domain
and full-resolution layout match. The normal repair must cover the full
capture domain. Special/dynamic commands, lifecycle graphs, framebuffer
captures, full-Kawase diagnostics, and direct final-composite inputs are
excluded. No partial validity is inferred. The plan checks the current scene
command generation again before publishing or borrowing a capture.

One owner is selected in graph order. Duplicate checkpoint admission is
suppressed for eligible destinations; missing cache admission or an unavailable
source falls back to independent capture. A persistent owner must have been
populated in the current frame; a transient owner must have successfully
materialized the full domain. Alias bindings never release the owner's lease.
The owner survives until the latest logical consumer's last use, or normal
graph cleanup on failure. Transient extension requires conservative headroom
for the original graph peak plus the held sources, evaluated after scene-work
preservation. The candidate scan is capped at 64 captures and 4096 source
commands per identity, with at most 4 MiB of grouped owner textures. No new
GPU sync or copy. Trace event `shared_capture_reuse` reports elided capture
pixels. This is not cross-frame deduplication or partial-region merging.

### Frame-local shared blur subgraphs

With both shared capture and shared blur enabled, the plan propagates source
identities through ordinary one-input Kawase stages. It matches the actual
shader variant (including first-downsample decode and canonical final Up2),
exact radius bits, logical domain, and input/output dimensions. Only fully
materialized outputs are eligible. At execution, a second stage borrows an
owner only if its input was actually aliased to the same logical producer;
physical pool ID reuse is not proof of content equivalence. Failed aliases
therefore cannot authorize downstream sharing. Retained-output candidates,
fused capture consumers, diagnostics, non-Kawase stages and partial writes
are excluded. One owner lease lasts through the final logical consumer, with
cleanup on failure. The 4 MiB owner cap is shared with P13; the additional
scan is limited to 256 reachable Kawase candidates. No new GPU queries, waits
or copies. `shared_blur_reuse` traces each elided physical stage and texels.
Keeping intermediate owners alive may increase the live working set, so
conservative graph-peak headroom remains required. This is not cross-frame
blur reuse, partial-region sharing or whole-chain dead-work elimination.

### Whole-chain dead work elimination

With the P13/P14 policies and `TYPHON_EFFECT_WHOLE_CHAIN_DEDUP=1`, a pair
of equivalent, contiguous, closed SurfaceCapture + ordinary Kawase chains
can share only their final intermediate. The proof checks every logical
consumer and lifetime expiry (including unselected passes), checkpoint
references, retained-output candidates, and exact P14 shader identities.
It requires a single consumer at each step and a single alias per owner
stage; branches, additional aliases, backdrop capture and partial outputs
keep the previous path. The chain is bounded to sixteen passes. No material
or Composite is removed.

Only the final owner extends its lease. Runtime certificates are propagated
through successful full-domain transient writes of the original chain. The
second chain can be skipped before individual pass preparation only when
the final owner is certified and still resident, the scene generation
matches, all destination bindings are absent and conservative budget
headroom is available. Otherwise the duplicate chain executes independently.
No skipped intermediate can have a side consumer or unrelated lease expiry.
The trace event `whole_chain_reuse` reports skipped passes and pixels;
`shared_owner_bytes` is the sum of planned extended owners, not the actual
allocation peak. No new GPU query, wait, copy, or presentation change.

### Adaptive shared-graph resource admission

`TYPHON_EFFECT_ADAPTIVE_GRAPH_RESOURCES=1` refines transient sharing
admission without changing the hard pool budget or GL ownership. The ordinary
all-pass path first retains the original conservative admission bound when
there are no retained promotions or extended owner retirement events inside
potentially elided chains. When that bound rejects sharing, or the schedule
has these complications, the detailed path constructs an inclusive lifetime
envelope using graph execution positions, not numerical pass IDs. It charges
all original textures (including possible independent fallback allocations),
extends shared owners only through their planned last consumer, and charges
unselected retirement events, retained promotions, and owner retirement
inside potentially elided chains through graph cleanup. The closed-chain
proof allows its private intermediates to use ordinary lifetimes: they are
absent on success, normally retired on failure. Malformed or inconsistent
referenced texture lifetimes reject detailed admission. This is an upper
bound, not an optimistic estimate assuming every alias will succeed.

Only checked-out leases consume non-evictable base budget in the detailed
path; idle scratch remains available to the existing reuse/pressure eviction
policy. Already-bound graph resources may be counted twice conservatively.
No cache is forcibly evicted by the planner; existing pool checkout enforces
the hard budget and may retire idle textures. `shared_fallback_peak_bytes`
is present when the detailed estimate succeeds, absent on the fast path or
invalid estimates. The earlier sharing flags are still required for each
corresponding optimization. This does not alter GPU execution order or
physical synchronization, predict allocator/driver VRAM overhead, or guarantee
that optional sharing is always cheaper than independent rendering.

### Selective shared-resource admission

With `TYPHON_EFFECT_SELECTIVE_RESOURCE_ADMISSION=1` and P16 enabled, the
admission path considers independent sharing components when the full
fallback envelope exceeds available budget. The component graph joins effect
instances connected by capture aliases, blur aliases or whole-chain reuse;
all transient owners of a connected component are admitted together. This
conservatively preserves the dependency closure rather than maximizing
individual stage reuse. Already-resident, current-frame-valid checkpoint
captures keep the existing P13 reuse path: their leases are included in the
non-evictable base and need no additional transient reservation.

The selector ranks components by estimated saved texel/tap work per retained
owner byte, with a fixed per-pass work proxy and graph order as deterministic
tie-breaker. This is a heuristic, not observed GPU time or a globally optimal
packing algorithm. It certifies each tentative union using the P16 inclusive
fallback envelope, rolls back rejected groups, and continues to later groups.
At most 32 trials are allowed, further limited by an approximate 65536-item
scan budget (at least one trial). Untried or rejected transient groups execute
independently. Invalid estimates cannot admit a group. No additional trial
work is done when all sharing fits or only one connected group exists.
Checkpoint admission happens before this selection; rejected duplicate
captures with suppressed cache admission may use the independent transient
fallback. This does not alter pass order, cache budgets or GL synchronization.

The `shared_resource_admission` trace reports candidate and admitted group
counts, planned and admitted owner bytes, and the certified fallback peak
when a subset fits. If no subset fits, the peak remains the rejected full
estimate. Group counters are emitted only for selective trials, not the
ordinary all-fit path. The actual runtime validity checks remain authoritative.

### Graph-aware scratch pressure eviction

`TYPHON_EFFECT_GRAPH_EVICTION_FORECAST=1` adds a bounded frame-local
forecast of upcoming scratch allocation keys to the existing pressure
policy. The forecast uses graph execution positions (not numeric pass IDs),
the first selected reference to each unbound logical texture, and the exact
allocation key including dimensions, format, filtering and working space.
Output and externally bound precomputed textures are excluded. A sufficient
resident-plus-all-logical-texture byte bound bypasses forecast construction
when ordinary graph allocations cannot cause pressure. Forecast metadata is
capped at 8192 graph/reference items; oversized or invalid forecasts use the
existing policy. No forecast is carried across graph executions.

Under allocation pressure, idle keys with no upcoming request retire first,
then those with the farthest upcoming request. Existing residency tier, LRU
and texture ID remain deterministic tie-breakers. Exact-key idle checkout
still precedes eviction; checked-out leases remain absolutely ineligible,
and the hard budget and retirement accounting are unchanged. The forecast
is cleared on both normal completion and ordinary error return, before
session cleanup. Warm/cold maintenance, persistent-cache retirement and
preflight allocation policy are unchanged. The forecast is advisory: skipped
aliases/fused passes can make an anticipated request unnecessary, same-pass
requests are approximated, and multiplicity of identical idle allocations
and future frames are not predicted. There are no new GPU waits or queries.

P18 and P19 are enabled by the qualified startup profile after repeated
release headless measurements reduced allocation churn and pressure-path
latency. The earlier unfavorable isolated timing is retained in the
qualification record. P19's marginal timing remains variable, and native
DRM qualification is outstanding. The ample-budget bypass remains active;
set either flag to 0 to isolate or roll back the eviction policy.

### Cost-aware graph eviction

With `TYPHON_EFFECT_COST_AWARE_EVICTION=1` and P18 enabled, pressure
victims are ranked by estimated lost recreation value per byte freed.
A cold prior of 4000 + bytes/16 is refined by a context-local bounded
64-key EWMA of host allocation submission durations, measured around
GL object creation, parameter setup and storage allocation. Four samples
are required; zero, over-100ms and stale samples (4096 pool checkout clock
ticks) are excluded, and learned costs are clamped to a range around the
prior. The model does not measure GPU allocation stalls or physical VRAM.
Near requests carry higher weight; idle warm keys with no predicted request
retain some value. A sufficient single victim can replace a greedy batch
when its estimated total lost value is smaller. This is a bounded heuristic,
not globally optimal packing. The hard budget, idle-only eligibility,
retirement accounting, exact-key checkout and forecast lifetime are unchanged.
Timing is enabled only for real GL creation within an active P19 forecast.
No new queries, waits or content-validity authority. When P19 is disabled,
P18 (or ordinary LRU) retains its previous victim ordering. The policy is
experimental: repeat headless results reduced churn and CPU latency, but
the P17 GPU median has not yet been recovered.

### GPU completion-aware scratch residency

`TYPHON_EFFECT_GPU_AWARE_RESIDENCY=1` requires the existing GPU timestamp
profiler (`TYPHON_EFFECT_GPU_TIMING=1`). A bounded context-local history
records up to 32 resolved effect-graph end scopes. Only valid timestamp
pairs publish completion; missing, invalid and disjoint timing evidence
never certifies an allocation. The pool stamps successful returns made
within a timed graph; returns outside a tracked scope clear the stamp.
At the next graph the pool receives a snapshot of the completion history.
Scope completion is advisory command-stream evidence, not pixel validity
or explicit synchronization for external users of a texture.

When an exact-key checkout has multiple idle candidates, a candidate whose
prior graph completed is preferred. Otherwise the normal first-idle
checkout is preserved; no extra allocation is made to avoid an unobserved
completion. Unknown and unobserved candidates remain usable by GLES command
ordering. Checked-out leases and hard budgets are unchanged. The scope ends
at graph cleanup, including ordinary execution errors. The trace event
`gpu_aware_residency` reports ready, unobserved, unknown, preferred reuses
and unobserved evictions. No additional timing queries or waits; the existing
EXT disjoint validation also covers the completion history. Missing profiler
support falls back to normal pool behavior. The pressure victim ranking is
unchanged: an experimental unobserved-work penalty was removed after A/B
showed inconsistent latency and more churn. Scope observations cannot prove
whether a particular allocation is still being used at a specific instant.
This remains an opt-in preference/diagnostic, not a GPU stall fix.

### Adaptive scalar FP16 intermediate storage

`TYPHON_EFFECT_ADAPTIVE_TEXTURE_FORMATS=1` is an opt-in physical format
selection for transient, ordinary effect graphs. It preserves RGBA16F for
general colored data. A standalone built-in ColorMatrix with four
bit-identical finite output rows and biases (GL column-major uniforms)
proves equality of its output channels. The proof can propagate through
ordinary linear-space, single-input Kawase down/up stages, without an
output encoding conversion. Eligible consumers must be ordinary built-in
shader sampling passes (Kawase or final Composite/OutputPostProcess).
Unsupported consumers, custom shaders, fused stages, checkpoint-dependent
and precomputed graphs, retained output candidates, already-bound outputs,
and legacy/diagnostic execution are excluded. Ordinary graphs without a
scalar-producing matrix bypass the indexed analysis. Analysis is bounded
by 8192 graph/reference items; missing or inconsistent producer information
fails closed. The capability gate requires GL_EXT_color_buffer_float on the
existing GLES3 context.

The physical allocation uses R16F (2 estimated bytes per texel) and a fixed
RRRR sampling swizzle, preserving the scalar channel's FP16 precision.
RGBA16F uses 8 estimated bytes per texel. No shader rewrite, quantization
change, reduced alpha precision, or transfer-function approximation is
introduced. Texture format is part of the exact allocation key; the
pressure forecast uses the corresponding physical key. Existing logical
lifetime/admission estimates remain conservative RGBA16F estimates. The P7
GPU shader cost model currently assumes logical storage size, so its enabled
path excludes compact format selection. Capture, retained/precomputed and
lifecycle storage remain unchanged. The optional format's framebuffer is
validated by the normal render-target path. No new per-pass GPU sync.

`compact_texture_bindings` counts compact acquisitions, and
`compact_nominal_bytes_saved` sums the six-byte-per-texel difference for
those acquisitions (not peak memory or measured memory traffic). Pool
estimated residency uses actual chosen format keys. The RTX 3060 Ti GLES
fixture was pixel-exact, but this does not establish precision equivalence
on every driver or qualify HDR/native DRM execution. The policy is not a
lossy general-purpose blur optimization and does not save memory for
ordinary colored background blur. Remains experimental.

### Physical resource plan memoization

`TYPHON_EFFECT_PHYSICAL_PLAN_MEMO=1` enables a context-local three-entry
LRU of immutable physical metadata. Keys compare the ordered logical texture
plans, pass IDs, ordered inputs/outputs, pass kind, and exact predicates
read by the scalar-format proof. Damage, irrelevant shader parameter
changes, and frame serials are not part of this key. No hash or graph pointer
alone establishes equality. Oversized graphs (more than 8192 texture/pass/
input items) use the existing uncached path.

Entries contain the nominal graph peak and shared indexed release tables
(tiny/sparse graphs retain the direct scan). Validated original inclusive
lifetimes and scalar-format candidates are built lazily. P16/P17 still
compute each trial's extended retirement points and sweep using current
selection, promotions, sharing candidates and budget; admission, GL leases,
checkpoint contents and pixel validity are never cached. P21 reuses the
scalar proof only for a fully selected graph without bound intermediates
or retained candidates; its other capability/diagnostic guards still apply.
Partial selections and dynamic exclusions are analyzed afresh. The
`physical_plan_memo_hit` execution statistic describes the runner lookup;
it can also hit the same frame's checkpoint preparation, not only a prior
frame. This is an opt-in CPU planning optimization, not a new GPU policy.

### Incremental sharing topology

`TYPHON_EFFECT_INCREMENTAL_SHARING_PLAN=1` requires the P22 physical
resource memo and P13 sharing. The memo key now includes exact instance
IDs and ordered checkpoint dependency IDs, not merely their emptiness;
the size bound includes checkpoint edges. Each entry lazily caches pass
positions, producer positions, terminal consumer inputs, first ordinary
Kawase downsample positions (by instance), and structurally closed P15
chain spans. The same closed-chain proof is used by both memoized and
uncached execution, including the global consumer/pin/expiry checks.

The cached evidence does not identify equivalent source pixels. P13/P14
still build frame-local source identities, compare ordered scene command
indices and shader parameters, and verify full materialization. P15
rechecks selected passes (including the consumer), retained-output
exclusions and actual alias equivalence before accepting a cached span.
Live ownership, admission, readiness, scene generation, and fallback
remain dynamic. Changes in anchor, radius or shader variant can preserve
the static topology but cannot bypass the dynamic equality checks.

Sharing preparation passes the same immutable P22 plan to checkpoint
admission and graph execution, avoiding redundant key comparisons in the
same frame. The new `sharing_topology_memo_hit` statistic means that the
sharing indexes already existed, not simply that a P22 entry was found.
Oversized graphs and disabled policies retain the uncached sharing path.
This is an opt-in CPU planning optimization, not cross-frame texture
content reuse.

### Incremental resource admission

`TYPHON_EFFECT_INCREMENTAL_RESOURCE_ADMISSION=1` requires P16/P17 and
P22. The ordinary all-fit and rejected-full-envelope checks are unchanged.
Only on the selective pressure path, an exact frame-local envelope is
built from the memoized validated lifetimes, including current selection
and retained-output cleanup extensions. A balanced delta segment tree
stores subtree sums and maximum prefix sums. Extending an inclusive
lifetime adds bytes at the original cleanup boundary and subtracts bytes
at the new boundary; two point updates cost O(log P), and the root yields
the current peak in O(1). Each candidate group is transactional: commit
its extensions if the exact peak fits the available budget, otherwise
undo them. Unknown/duplicate/already committed owner IDs fail closed.
Construction rejects invalid or nonmonotonic extensions and falls back
to the existing complete estimator. The tree is bounded to 8192 pass and
texture items; signed i128 deltas accommodate the bounded sum of u64
allocation sizes without intermediate overflow.

The original group ranking, selection order, trial cap, checked-out base
budget, and conservative full-fallback semantics remain unchanged. No
admission decisions or mutable envelope are carried across frames.
`incremental_admission_used` indicates a successful construction on the
selective path. Ample-budget frames do not build the tree. No texture
ownership, GPU synchronization or shader behavior changes. Remains opt-in.

### Calibrated admission ranking

`TYPHON_EFFECT_ADAPTIVE_ADMISSION_COST=1` requires selective P16/P17
admission and the existing P7 GPU timing/cost model. The ordinary all-fit
path is unchanged. On the selective path, candidate groups enumerate the
ordinary blur passes they would avoid (including the blur portion of a
closed P15 chain). Each prediction uses the same P7 physical work key,
full output domain and canonical policy as ordinary timed execution.
Fused capture/downsample paths and diagnostic execution are excluded.
The lookup uses only previously completed scopes; no queries, waits or
exploratory rendering are added. Existing P7 sample-count, scope-age,
invalid/disjoint and matching-feature rules apply.

Only when every group has blur work and every such pass has a valid
prediction does the whole ranking switch from nominal work units to
predicted blur nanoseconds per retained byte. Capture costs are not
predicted by P7; the calibrated score is explicitly a blur-only proxy,
not total scene-capture savings. Missing, stale or incompatible evidence,
capture-only components and arithmetic overflow preserve the original
nominal ranking for all groups. No mixing of incompatible units. The
existing deterministic tie-break, trial cap, P16/P24 fallback envelope,
checked-out base budget and actual sharing validity are unchanged.
`adaptive_admission_cost_used` and `calibrated` in the admission trace
indicate that the common predicted-cost basis was selected, not that
actual savings were measured. Remains opt-in.

### Capture-aware admission ranking

`TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST=1` extends P25 with a
context-local history of full transient SurfaceCapture Replay durations.
It enables the existing bounded capture cost history, with an explicit
transient-target class distinct from P12 persistent scene repair. Samples
use the same feature extractor as predictions: instance, unscaled physical
domain, ordinary replay command count, canonical semantics and capture
class. Unsupported commands, checkpoint dependencies, partial/overflowed
materialization, fused captures, diagnostic execution and failed/dropped/
disjoint scopes are excluded. A full single-region sample needs four
independent recent completed scopes, with the existing 120-scope age cap.
No additional queries or GPU waits are issued.

Under selective pressure, the candidate score can sum predicted capture
and ordinary blur GPU nanoseconds. All candidate groups must have complete
comparable evidence; otherwise the complete P25 blur-only ranking (or its
nominal fallback) is preserved. Capture-only target groups can qualify;
SceneCapture costs are not modeled by this extension. No validity,
ownership, hard-budget or transactional envelope rules are changed.
`capture_aware_admission_cost_used` reports successful full-score ranking.
The history measures observed capture duration, which can include
allocation-induced GPU stalls and depends on the selected residency policy.
The P26 fixture selected a larger group and regressed GPU latency in both
A/B rounds. This is an experimental diagnostic/ranking option, not a
qualified performance improvement. Leave disabled by default.

### Pressure-aware admission guard

`TYPHON_EFFECT_PRESSURE_AWARE_ADMISSION=1` guards P26 with a separately
certified P25 (or nominal) baseline. Complete predicted capture/blur
scores propose a second selection through a fresh P24 envelope. A
changed owner set is accepted only when its fallback peak, total held
owner bytes, and extra live byte-pass exposure are no greater than the
baseline, its admitted group count is no smaller, and its predicted
saved GPU time is at least 20 percent larger. Both benefit totals use
the same P26 score basis. Identical selections retain the baseline.
Exposure is the exact sum of extended lifetime lengths times estimated
allocation sizes; it is a conservative residency proxy, not observed
or predicted physical driver evictions. The thresholds are deliberately
conservative heuristics. They do not prove that GPU latency will improve.

If P24 cannot construct an envelope, the guarded path retains the
baseline rather than running additional full sweeps. In the complete
selective case, at most two bounded P24 searches are run (up to 32 trials
each); no second search for all-fit graphs or unavailable cost history.
No new GPU queries, waits, allocations of GL resources or exploratory
frames. `pressure_admission_checked` reports an available full-score
alternative; `pressure_admission_rejected` reports a rejected different
selection or unavailable incremental envelope. `capture_aware_admission_cost_used`
reports an alternative actually selected, not simply a complete prediction.
The guard does not decompose intrinsic capture work from observed stalls,
or learn counterfactual eviction costs. It limits that uncertainty by
refusing a higher-pressure alternative. Remains experimental.

### Residency-aware admission forecast

`TYPHON_EFFECT_RESIDENCY_AWARE_ADMISSION=1` extends the P27 guard.
For eligible selective admissions it simulates both certified owner
sets from the same snapshot of pool metadata. The shadow follows
ordinary full-pass execution, elides the selected closed P15 chains,
retains their owners through the conservative release boundaries,
reuses exact physical texture keys, and evicts only idle entries
using a deterministic LRU approximation. Existing checked-out entries
remain busy. No GL allocations, driver calls, real lease changes or
resource event-counter changes are made. The simulation is bounded
to 256 graph/reference items and 128 resident slots per alternative.

Forecasts report allocation count, eviction count, estimated evicted
bytes and estimated host recreation submission cost. The last metric
uses P19's recent per-key history when available, otherwise its cold
prior. It is not a GPU cost or a prediction of physical driver VRAM
traffic. P28 does not add host and GPU nanosecond estimates together.
It cannot relax P27: a different selection must satisfy every P27
criterion and must also not increase any forecast churn metric.
Unavailable forecasts reject otherwise eligible alternatives. Identical
selections require only one simulation. The ordinary all-fit path is
unchanged. Eligibility excludes partial selections, per-stage aliases,
checkpoint dependencies, retained promotions, prebound intermediate
resources, fusion, compact formats and diagnostic execution.
The current model does not reproduce scratch protection epochs,
P18/P19 eviction victim ordering or P20 reuse preference; its counts
are advisory, and successful chain reuse is assumed. It does not
forecast the causal impact of allocation churn on GPU stalls.

The optional `residency_admission_forecasts` statistic and
`residency_admission_forecast` trace report baseline and alternative
predictions, and `residency_admission_rejected` reports an otherwise
acceptable alternative blocked by this additional guard. Experimental.

### Incremental residency forecast

`TYPHON_EFFECT_INCREMENTAL_RESIDENCY_FORECAST=1` selects an alternative
implementation of the P28 LRU shadow when P22 metadata is available.
The three-entry physical plan memo lazily stores dense pass/texture
reference indexes and exact texture keys. For each candidate, current
skip/alias masks and retirement boundaries are converted to acquire and
release events, preserving the input/output ordering and logical release
order of P28. Identical event prefixes execute once against a fresh
snapshot of the pool; the indexed shadow is cloned only at divergence.
Identical schedules require no branch. Idle slots are indexed by exact
texture key with 128-bit masks, reuses preserve earliest creation ID,
eviction preserves the same LRU/id ordering, and releases use direct
slot indices. Cleanup after skipped retirement passes cannot alter
reported churn metrics. No simulated state or allocation forecast is
carried across frames; the current pool, cost history, budget and dynamic
retirement rules remain authoritative inputs.

The same 256-item and 128-resident-slot bounds apply. Failure to build
or run the indexed forecast falls back to P28. The same conservative
P27/P28 decision rules and eligibility exclusions apply. The optional
`residency_shared_prefix` execution statistic is the number of events
shared by the pair (or all events of a single selection), and is absent
on the old path. This is a CPU optimization of the existing approximation,
not a new physical eviction policy or a GPU-stall predictor. Opt-in.

### Lazy residency forecast

`TYPHON_EFFECT_LAZY_RESIDENCY_FORECAST=1` avoids decision-irrelevant
P28/P29 counterfactual simulations. With the P27 guard active, the
alternative owner set is first compared with the baseline and checked
against the existing pressure/benefit criteria. Identical selections
and alternatives rejected by P27 do not require any residency
forecast. A genuinely different pressure-approved alternative still
requires the full P28/P29 churn check, including its conservative
fallback and unavailable-forecast behavior. The choice of owner set,
hard-budget certification, GPU work and leases are unchanged for the
same graph and evidence. This policy changes only the order and amount
of CPU planning and optional telemetry.

`residency_forecast_bypassed` records the short-circuit and the
`residency_admission_forecast_bypassed` trace explains the absence
of counterfactual counts. Disable the policy for diagnostic runs
requiring forecasts even for rejected alternatives. The bypass is
independent of whether the graph would have met the later forecast
eligibility restrictions. Opt-in pending release/native qualification.

### Sampled GPU cost observation and physical storage keys

P34 provides two independent diagnostic controls, preferred by the
qualified profile only when P7 is explicitly enabled. With
`TYPHON_EFFECT_COST_PHYSICAL_FORMATS=1` and active P7, cost features
read the actual bound pool storage bytes per texel for every input and
output. Compact R16F and ordinary RGBA16F therefore use different
cost buckets. A pass with unbound/external storage is excluded rather
than assuming its physical format. Existing nominal P7 behavior is
available via an explicit 0 or the off profile. P21 may coexist with the physical cost
model, but the counterfactual P25/P26 admission predictor remains
disabled when the compact-format set is nonempty: it cannot yet predict
the actual binding format of an unexecuted alternative.

`TYPHON_EFFECT_GPU_SAMPLE_INTERVAL` accepts integers 1 through 16
(qualified P7 default 4; off profile and invalid values fall back to 1).
When the P7 model alone
is observing, measure the first eight eligible graph attempts then
one per interval. Unmeasured graphs issue no graph/pass timestamp
queries; their scope-age clock still advances. Precomputed timing
is unchanged. Continuous sampling is retained for stall diagnostics,
capture cost history, GPU-aware residency and adaptive admission
policies; these take priority over the requested interval. This is
a deterministic diagnostic sampling policy, not an adaptive control
of rendering or a new scheduler authority. It can undersample
periodic workloads; full timing remains the reference for qualification.
The existing query pool and collection path remain allocated/available.
Neither switch enables GPU timing or cost modeling by itself.
Without P7 the qualified production rendering path is unchanged.

### Opportunity-only GPU residency

P35 adds `TYPHON_EFFECT_OPPORTUNITY_GPU_RESIDENCY=1`, requiring
P20 (`TYPHON_EFFECT_GPU_AWARE_RESIDENCY=1`) and GPU timing. It skips
completion classification when the first idle exact-key texture has
no later idle alternative with a different graph-scope stamp. Equal
stamps have identical completion classification, so they cannot change
the first-idle preference. When distinct evidence exists, the
original completed-first selection and deterministic ordering remain
unchanged. No new waits, queries, allocations, lease rules or eviction
priorities are introduced.

The bypassed selections increment `bypassed_reuses` instead of the
classified ready/unobserved/unknown reuse counters. `choice_opportunities`
counts selections with distinct evidence (not necessarily changes);
`preferred_reuses` still counts actual changes to the first-idle choice.
Do not interpret bypassed selections as completed GPU work. Eviction
telemetry uses an equivalent constant-time unobserved-stamp check
rather than searching the completion history. The original P20 path
also avoids redundant classification. GPU timing remains necessary
when P20 is active; P35 only removes decision-irrelevant CPU work.
The qualified profile keeps P20/P35 disabled pending release/native
qualification.

### Unified physical plan

P36 adds `TYPHON_EFFECT_UNIFIED_PHYSICAL_PLAN=1` (requires P22).
A prepared ordinary graph session resolves the physical plan once,
including an oversized-graph refusal, and passes that result through
checkpoint admission, sharing planning and graph execution. The
reported physical memo hit reflects the actual lookup, rather than
reuse of a newly created plan within the same session. P23's static
sharing topology is reused on eligible graphs even if the separate
P23 switch is off. An ordered list of statically eligible capture
positions avoids scanning unrelated passes during candidate enumeration.
The existing cap, frame-local selection, capture identity, damage,
retained-output and actual alias provenance checks remain authoritative.
No rendered contents or dynamic sharing decision is persisted.
Lifecycle execution already uses a single lookup. The policy is
experimental, not part of the qualified default profile.

### Opportunity-gated admission cost

P37 adds `TYPHON_EFFECT_OPPORTUNITY_ADMISSION_COST=1`, requiring
P25 and its existing timing/model prerequisites. Only in the
selective admission pressure path, with exactly two nonzero-work,
nonzero-byte groups, skip calibrated ranking when the larger nominal
work-per-retained-byte ratio exceeds twice the smaller one. The
integer comparison is checked and order-independent. Equal/nearby
scores, larger candidate sets and invalid scores keep the original
calibration path. No model prediction, alternative envelope or
residency simulation is needed when bypassed; the ordinary exact
budget certification and deterministic nominal ranking still run.

This is an experimental heuristic, not a mathematical bound on
actual GPU time. A nominally dominant group may be inferior under
driver stalls or other workloads. Cost-model observation and the
per-owner pass lists still exist when P25 is enabled. Telemetry
`admission_cost_bypassed` counts selective decisions that skip the
calibrated policy, not all-fit graphs. P37 does not activate P25 or
any other dependency implicitly. Qualified defaults are unchanged.

### Policy-aware residency forecast

P38 adds `TYPHON_EFFECT_POLICY_RESIDENCY_FORECAST=1` (requires
P28 and P18; respects the P19 cost-aware eviction switch).
The qualified profile selects it automatically when P28 and P18
are requested and P20 is not requested. Explicit 0 or the off
profile retains the LRU predictor. The dependency resolver still
requires the complete P28 prerequisite chain.
The bounded metadata shadow uses the same idle-victim batch
selection as the live pool, including next-use ordering, scratch
epoch protection and recurrence, lost recreation value per byte,
and single-sufficient-victim selection. It reproduces the live
forecast's original full selected graph positions, including
positions subsequently elided by successful chain sharing. The
existing P28 eligibility restrictions and hard admission guard
remain in force. P38 takes precedence over the P29 LRU prefix
simulator; P30/P37 can still bypass decision-irrelevant work.

This is not a GPU completion or allocation oracle. The recreation
history is frozen at the snapshot: the live driver can provide new
allocation samples during execution. Epoch wrap, an already active
eviction forecast or active P20 completion-aware residency cause
the policy forecast to refuse rather than substitute LRU. Other
P28 restrictions (bounded graph/resident counts, ordinary full
selection, no external intermediate/compact bindings) remain.
Actual allocation failures, fallback execution, hidden driver
residency and elapsed-time maintenance are not simulated. P28 and
P20 remain disabled in the qualified profile; no additional production
work is introduced by the conditional default.

## Runtime policy switches

Startup resolves the experimental policy dependencies before execution. A
requested child with a disabled prerequisite remains disabled and emits
`event=effect_policy_disabled` with its missing prerequisite; no parent is
implicitly enabled. Capture-aware admission (P26) additionally requires
the explicit P27 pressure guard, P24 incremental admission, P25 adaptive
cost and GPU timing/cost-model requests. An invalid combination falls back
to the qualified parent policy, never to unguarded P26. If P28 is requested
without its required whole-chain deduplication, P26 is also disabled rather
than silently dropping the stricter residency guard. The old unguarded
ranking remains available only inside controlled internal test fixtures.
Runtime capability, per-graph proof and complete cost-evidence checks still
apply; a valid startup configuration does not certify GPU performance.
Native startup now defaults to the qualified profile: Regional demand
(P4), P11–P19, P21, P22 and P24. P3 remains independently enabled. Set `TYPHON_EFFECT_PROFILE=off` for a rollback to the
previous experimental defaults, or set an individual flag to `0`.
Explicit individual overrides always win, subject to dependency and
runtime proof gates. Existing test fixtures default to the reference
profile and the qualified-profile fixture exercises the actual resolver.
This promotion combines repeated release headless GLES A/B and isolated
CPU measurements with the P33 correctness gate, not native DRM
qualification. GPU timing/cost model, P20, P23 and P25–P30 remain
opt-in. P24 uses the prepared sweep for at most two trials and at most
128 graph/reference items unless the P27 comparison needs the tree.
P26 target capture training excludes scopes with pool allocations or
evictions during graph execution; existing P12 scene-repair training and
diagnostic timings are unaffected. This exclusion does not establish
intrinsic GPU cost or a production benefit for P26.


Effect behavior is controlled by environment variables read at startup. The
policy variables accept case-insensitive values; an unrecognized value emits a
warning once and uses the fallback named below. Defaults are the values taken
when the variable is unset.

| Variable | Values | Default | Notes |
| --- | --- | --- | --- |
| `TYPHON_EFFECT_CANONICAL_BLUR_SEMANTICS` | `canonical`, `legacy` | `canonical` | Unrecognized values fall back to `legacy`. |
| `TYPHON_EFFECT_TERMINAL_BLUR_FUSION` | `on`, `off` | `on` | Fuses the terminal Kawase passes. Unrecognized values fall back to `off`. Disabled while `TYPHON_EFFECT_DEBUG_KAWASE_MODE=full`. |
| `TYPHON_EFFECT_CHECKPOINT_DEPENDENCY_PRUNING` | `on`, `off` | `off` | Newer path, off by default. Unrecognized values fall back to `off`. |
| `TYPHON_INCREMENTAL_GRAPH_COMPILE` | `0` disables | enabled | Damage-only graph refresh; exact-key lookup and full lowering remain available. |
| `TYPHON_EFFECT_GPU_COST_MODEL` | `1` | off | Requires GPU timing; observational only. |
| `TYPHON_EFFECT_DEMAND_PLANNER` | `legacy`, `regional` | `regional` (qualified profile) | Profile off defaults to legacy. Explicit choices win; unrecognized values fall back to `legacy`. `astreactl effects planner legacy\|regional` switches it at runtime. |
| `TYPHON_EFFECT_COST_PHYSICAL_FORMATS` | `0`, `1` | `1` with qualified P7 | Requires P7; train using actual pool bindings and allow P21, excluding unknown external storage. |
| `TYPHON_EFFECT_GPU_SAMPLE_INTERVAL` | `1`–`16` | `4` with qualified P7; otherwise `1` | Stride after eight graph attempts for standalone P7 diagnostics; dependent policies retain continuous timing. |
| `TYPHON_EFFECT_LAZY_RESIDENCY_FORECAST` | `1` | unset | Requires P27/P28; bypasses forecasts that cannot influence the admission decision. |
| `TYPHON_EFFECT_INCREMENTAL_RESIDENCY_FORECAST` | `1` | unset | Requires P22/P28; memoized indexed allocation schedule and shared-prefix simulation with P28 fallback. |
| `TYPHON_EFFECT_POLICY_RESIDENCY_FORECAST` | `0`, `1` | conditional (P28/P18 without P20) | Requires P28 and P18; uses live eviction ranking and frozen recreation history instead of LRU. |
| `TYPHON_EFFECT_RESIDENCY_AWARE_ADMISSION` | `1` | unset | Extends P27 with a bounded metadata-only LRU churn forecast and additional non-regression guard. |
| `TYPHON_EFFECT_PRESSURE_AWARE_ADMISSION` | `1` | unset | Guards P26 with P25 and P24; requires no increase in conservative memory pressure proxies and a predicted benefit margin. |
| `TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST` | `1` | unset | Requires P25, P24 and explicitly enabled P27 pressure guard; experimental complete target capture plus blur cost ranking; not qualified for promotion. |
| `TYPHON_EFFECT_OPPORTUNITY_ADMISSION_COST` | `1` | unset | Requires P25; skips calibration for exactly two groups with strict >2x nominal efficiency separation. |
| `TYPHON_EFFECT_ADAPTIVE_ADMISSION_COST` | `1` | unset | Requires P7 timing/cost and P16/P17; ranks selective sharing groups by predicted ordinary blur time per retained byte when all predictions are available. |
| `TYPHON_EFFECT_INCREMENTAL_RESOURCE_ADMISSION` | `0`, `1` | `1` | Requires P16/P17/P22; exact transactional prefix-sum envelope for selective group admission. |
| `TYPHON_EFFECT_UNIFIED_PHYSICAL_PLAN` | `1` | unset | Requires P22; shares one physical plan lookup and static capture candidate index across the ordinary session. |
| `TYPHON_EFFECT_INCREMENTAL_SHARING_PLAN` | `1` | unset | Requires P22 and shared capture; memoizes static P13-P15 sharing topology, not content or admission. |
| `TYPHON_EFFECT_PHYSICAL_PLAN_MEMO` | `0`, `1` | `1` | Experimental context-local reuse of immutable resource layout, lifetime indexes and eligible format proofs. |
| `TYPHON_EFFECT_ADAPTIVE_TEXTURE_FORMATS` | `0`, `1` | `1` | Experimental proof-based scalar FP16 storage for compatible transient intermediates; requires renderable R16F and canonical semantics. |
| `TYPHON_EFFECT_OPPORTUNITY_GPU_RESIDENCY` | `1` | unset | Requires P20; bypasses completion classification when no distinct idle alternative exists. |
| `TYPHON_EFFECT_GPU_AWARE_RESIDENCY` | `1` | unset | Requires GPU timing; experimental exact-key checkout preference using observed graph completion and residency telemetry. |
| `TYPHON_EFFECT_COST_AWARE_EVICTION` | `0`, `1` | `1` | Requires P18 forecast; ranks idle pressure victims by estimated recreation value per freed byte and compares sufficient single victims. |
| `TYPHON_EFFECT_GRAPH_EVICTION_FORECAST` | `0`, `1` | `1` | Frame-local next-request ordering of idle scratch pressure victims. Independent of sharing flags. |
| `TYPHON_EFFECT_SELECTIVE_RESOURCE_ADMISSION` | `0`, `1` | `1` | Requires P16 and shared capture policy; bounded component-level transient admission when the full sharing envelope does not fit. |
| `TYPHON_EFFECT_ADAPTIVE_GRAPH_RESOURCES` | `0`, `1` | `1` | Experimental lifetime-aware admission of shared graph resources; preserves the existing hard pool budget and independent fallback. |
| `TYPHON_EFFECT_WHOLE_CHAIN_DEDUP` | `0`, `1` | `1` | Requires P13/P14; retains only the final intermediate for eligible pairs of closed target-content blur chains. |
| `TYPHON_EFFECT_SHARED_BLUR_DEDUP` | `0`, `1` | `1` | Requires shared capture dedup; experimental exact frame-local Kawase subgraph sharing. |
| `TYPHON_EFFECT_SHARED_CAPTURE_DEDUP` | `0`, `1` | `1` | Experimental frame-local sharing of fully materialized, equivalent Replay capture textures. |
| `TYPHON_EFFECT_ADAPTIVE_CAPTURE_COST` | `0`, `1` | `1` | Requires regional Replay capture. Selects certified partial vs full replay by area/fragmentation; GPU timing enables optional learned cost history. |
| `TYPHON_EFFECT_REGIONAL_REPLAY_CAPTURE` | `0`, `1` | `1` | Experimental bounded repair of dependency-free persistent Replay captures; unchanged-source zero-copy and full refresh remain available. |
| `TYPHON_EFFECT_REGIONAL_RETAINED_DAMAGE` | `1` | unset | Experimental: propagates proven bounded changes between retained backdrop effects; unknown composition changes invalidate dependent caches. Full checkpoint reuse keeps its stricter proof. |
| `TYPHON_EFFECT_RETAINED_TRACE` | `1` | unset | Logs retained blur output hits every 300 executed graphs. A blur whose backdrop is causally unchanged composites from its last pre-composite texture and skips capture and Kawase passes. Unchanged means no command below it changed, or only surface pixels changed with unchanged geometry and the frame's scene damage misses the blur's sampled region (a window scrolling next to the shell bar or dock); `astreactl effects retained [on\|off]` toggles the cache and reports cumulative hits/candidates, plus pass counters: executed passes by kind for blurs on their own versus the shared shell backdrop, shared backdrop builds/hits, scene captures per instance id, retained outcomes and stability miss reasons, and a sampled snapshot of the last effect scene with any shell blur demoted off the shared backdrop and the command that caused it. Diff two snapshots over a known number of frames to get passes per frame. |
| `material.json` | `astreactl effects passes [1..6\|default]` (or `overrides.blurPasses` in `material.json`) | 3 | Maximum Kawase depth of the builtin background material, persisted as a material override. The blur slider spans a log scale from a light two-level blur to the full size this depth reaches (≈0.71·2^depth·4 px sigma); light settings use fewer levels. Capture domains snap to the `2^passes` output lattice so the blur grid never moves with the region. |
| `TYPHON_EFFECT_PRECOMPUTED_WINDOW_BLUR` | `off`, `on` | `on` | See [Shared window blur](#shared-window-blur). |
| `TYPHON_EFFECT_RESOURCE_BUDGET_MIB`, `TYPHON_EFFECT_CHECKPOINT_CACHE_BUDGET_MIB` | positive integer MiB | built-in budgets | See [Resource limits and diagnostics](#resource-limits-and-diagnostics). |

Diagnostic switches, all off unless set: `TYPHON_EFFECT_EXEC_TRACE=1`,
`TYPHON_EFFECT_OWNER_DIAGNOSTICS=1`, `TYPHON_EFFECT_GPU_TIMING=1`,
`TYPHON_EFFECT_GPU_STALL_DIAGNOSTICS=1`,
`TYPHON_EFFECT_DEBUG_CAPTURE_MODE=replay|framebuffer` (default `replay`),
`TYPHON_EFFECT_DEBUG_KAWASE_MODE=partial|full` (default `partial`), and
`TYPHON_EFFECT_DEBUG_CHECKPOINT_CAPTURE_PATH` (default is the framebuffer
shader copy; `blit` forces the framebuffer blit). Two renderer switches live
outside the effects engine: `TYPHON_PARTIAL_REPAINT_COMPLEXITY_POLICY` (default
`adaptive-experimental`, alias `adaptive`) and
`OBLIVION_ONE_DISABLE_BUFFER_AGE=1`, which disables buffer-age based partial
repaint. Select `structured-experimental` or `legacy` to compare the older
policies; `TYPHON_REPAINT_GPU_FEEDBACK=0` disables adaptive GPU calibration.
Background damage occlusion is enabled by default; disable it independently
with `TYPHON_BACKGROUND_OCCLUSION_DAMAGE=0`. It only subtracts proven opaque
coverage and preserves conservative fallback for unverified scene/effect state.
The same ordered coverage proof now prunes content damage from intermediate
surfaces, not only the bottom full-output surface. Coverage is clipped to each
target and excludes same-owner occluders; changed proofs repair old coverage.
Raw source damage remains available for effects. Unknown history, unverified
effect influence, unstable geometry and region overflow preserve conservative
damage.

Frame-work visibility first uses a certificate attached to the physically
presented canonical scene, derived from the ordered damage coverage proof.
Only the matching visibility epoch and output are accepted. Geometry, opacity,
stack, effect and membership changes invalidate the epoch; pure content
commits do not. Protected backdrop
footprints and effect-owning families are excluded. Unknown effects, animated
geometry, capture sessions, multi-output scenes and stale evidence fall back
conservatively. Without a certificate, the single-output scale-1, effect-free
fallback uses the same exact bounded rectangle subtraction and supports unions
of opaque regions. All members of a toplevel family must be covered; focus and
interactive resize take precedence. xdg-shell v6+ clients receive the suspended
state when not eligible. Satellite XDG proxy windows follow the Wayland callback
contract; managed X11 without an XDG role does not gain geometric suspension.
Live toplevel capture keeps its source active. Unowned callback-only demand
follows surface visibility; mandatory publication, FIFO and explicit release
ownership remain independent of the geometric proof.

Cold SHM texture pressure management is enabled with a soft 128 MiB budget
(`TYPHON_COLD_SHM_BUDGET_MIB=0` disables it). Once per second under pressure it
uses full-output visibility rather than partial repaint demand, retaining
visible/currently demanded textures and requiring 15 seconds of cold residency
before evicting the oldest recreatable uploaded textures. Effect, preview and
lifecycle frames are excluded. Client-owned DMA-BUF backing is not evicted.
A separate warm DMA-BUF import-view cache sweeps at most once per second when
over 128 mappings or 256 MiB of known logical payload. Only unbound views that
have remained warm for 15 seconds are eligible, oldest first; active bindings,
client-owned backing and release fences are unchanged. The logical payload is
a pressure proxy, not a measurement of VRAM reclaimed. Set
`TYPHON_WARM_DMABUF_EVICTION=0` to disable the warm-view sweep.

### Occlusion hardware qualification

Use `bin/qualify-occlusion --pid PID --label LABEL --seconds 30 --output PATH`
to sample a running release compositor without modifying the session. The
optional repeated `--client-pid PID` measures the selected client processes
as well. Reports contain the running executable's SHA-256, the before/after
window layout, CPU time relative to one core, PSS, sampled NVIDIA SM and
framebuffer counters, and deltas of cumulative render/protocol counters.
A stable layout is necessary but not sufficient for an A/B comparison:
use the same application activity, output mode, refresh/VRR, and wallpaper
configuration; avoid compilation and unrelated interaction during sampling.

For the callback-only comparison, set `TYPHON_FRAME_OCCLUSION=0` in the
baseline session and omit it (or set it to 1) in the optimized session.
The independently gated damage path uses
`TYPHON_BACKGROUND_OCCLUSION_DAMAGE=0` for a damage-only control. The memory
controls above can be varied separately. Confirm visible and partially
occluded clients remain responsive, fully covered clients stop receiving
ordinary callbacks, uncovering restores callbacks, and effects/capture/resize
are correct. Repeat with a native animated Wayland client and a Satellite X11
client. Keep multi-output/unknown effects on their conservative paths.

`astreactl --json performance` now exposes the frame-occlusion cache hits,
replans, reclassifications, deferred callback admissions and number of
occluded roots under resourceEfficiency. These are process lifetime counters
except the root count, which is a gauge of the last synchronized proof.
The native scheduling certificate uses ordered exact-backdrop coverage while
damage retains the more conservative global halo. Shared/precomputed captures
keep global protection. The last-resolved-scene gauges
`frameOcclusionNativeBlockers` (bit mask) and
`frameOcclusionNativeCoveredSurfaces` distinguish proof admission from
coverage. Bits 0–9 respectively mean disabled, overview, special dim,
workspace transition, special transition, wallpaper echo, lifecycle/exit,
external overlay, resize-stable backdrop, presentation transform/clip.
Bits 10–14 mean projection mismatch, scene/effect count limit, natural-scale
presentation, untrusted/conservative effects, and continuous effect damage.
Zero flags do not guarantee coverage (bounded region complexity or actual
visible pixels may still prevent a certificate).
`frameOcclusionCertifiedSurfaces` and `frameOcclusionPolicyEligible` report
the last synchronized physically published certificate and scheduler admission.

Ordinary scene-region planning reuses up to three exact repair plans across
unchanged command topology by default. Set `TYPHON_SCENE_REGION_CACHE=0` to
rebuild the visibility plan on each frame for comparison. Effect capture
planning is independent and is not cached by this switch.
When an exact plan misses, unchanged repair rectangles can reuse their
occlusion decisions from the best of the two retained plans of the same command
generation. A bounded cost estimate accounts for clip density and avoided
region subtraction before rebuilding indices.
This requires disjoint, non-empty repairs, bounded scene complexity and
sufficient reuse to amortize the remapping. Lifecycle-marker plans use the
original path. Disable incremental reuse alone with
`TYPHON_INCREMENTAL_OCCLUSION=0`. The performance snapshot reports
`baseRegionIncrementalReusedRepairs`; `baseRegionCacheSavedPairs` includes
both exact-plan hits and incremental savings.
For stable, sufficiently complex scenes the ordinary planner lazily indexes
consecutive painter-order command blocks, with axis-strip bitsets for dispersed
commands. Queries skip only commands proven outside all original repairs.
Fractional occlusion endpoints on the exact 1/256 pixel grid are supported
within bounded coordinates; unsupported geometry, lifecycle markers and
changing topology retain the ordinary path. Spatial and incremental reuse
can coexist, preserving cached drawable decisions. Disable independently with
`TYPHON_SCENE_SPATIAL_INDEX=0`. The base-region command and pair counters
exclude spatially skipped work. Visible-region subtraction uses a dense,
length-bounded rectangle prefix and a single-piece fast path, avoiding
full-arena copies on simple coverage. Overflow still leaves the original
region intact before the conservative fallback. Performance snapshots expose
`baseRegionSpatialQueries`, `baseRegionSpatialIndexBuilds` (attempts),
`baseRegionSpatialSkippedCommands`, and `baseRegionSpatialSkippedPairs`.
On command rebuilds, ordinary unclipped single-quad surfaces can reuse raw
geometry from the preceding rebuild (8–128 scene surfaces). Group masks,
shadows, opacity, order and vertex offsets are regenerated. Viewport mapping is keyed by exact source bits and destination size;
opaque coverage is recomputed from the current surface even on cache hits.
Complex UV extent, aperture geometry and wallpaper echo use the original
path. Low hit rates suspend population with adaptive 4/8/16-rebuild backoff. Disable with
`TYPHON_INCREMENTAL_DRAW_COMMANDS=0`. The perf log and performance snapshot distinguish hits, eligible misses,
bypassed surfaces and surfaces drawn during adaptive suspension.
Graph compilation reuses the static capture and output influence regions of
fragmented effects (at least eight rectangles), independently of current
source damage. A 16-entry, fully associative thread-local LRU matches instance,
footprint, output bounds and full ordered visible region. Admission requires a
repeated sampled geometry hint; actual reuse always checks exact geometry.
Distinct output bounds can retain independent entries. The graph path avoids
cloning its unused source-query region. No GPU resources or frame damage are
retained. Simple regions use the original path. Disable with
`TYPHON_BLUR_DEPENDENCY_CACHE=0`. Performance snapshots expose
`blurDependencyCacheHits`, `blurDependencyCacheMisses`,
`blurDependencyCacheBypasses`, and `blurDependencyCacheAdmissions`. Counters
measure actual graph compilation work, not whole-graph memo hits.
Demand planning additionally retains a three-entry, thread-local structural
topology LRU independently of the whole-graph compile memo. Ordered instance
and pass identities, texture source kinds, and every dependency edge must
match exactly before reuse. The index, producer map, structural validation
result and final-pass positions are initialized once per topology (with
policy-specific work initialized lazily). No frame damage, region mapping,
sampling parameters, GPU resources or runtime fallback result is retained.
Graphs beyond the compiler node limits or 65,536 combined structural edges
are planned normally but not cached. This does not bypass graph compilation
when source damage changes. The manual CPU microbenchmark is
`cargo test --lib benchmark_prepared_topology_reuse -- --ignored --nocapture`;
native frame timing remains a separate qualification.
On a whole-graph memo miss caused only by changed source damage, incremental
compilation reuses the previous optimized exact and precomputed variants.
It requires exact equality of scene inputs, registry, output bounds and
compile options (the generation-only fields excluded by the existing memo
remain excluded). The immutable texture layouts, pass identities, sampling
parameters, lifetimes, fusion results and static checkpoint pruning proof
are retained. Output damage, final damage and visible clip fallback counts
are recomputed using the same bounded region operation as full lowering.
Capture geometry stays unchanged. Shell-consumer damage retains the existing
static-backdrop versus rebuild distinction. NormalizeInput is refreshed only
if the consuming stage radius is unambiguous; heterogeneous candidate
footprints fall back to full lowering. Scene, geometry, registry or options
changes still require a complete compile. The existing three-entry memo
bounds retention; no additional graph cache or GPU resources are introduced.
Disable this path with `TYPHON_INCREMENTAL_GRAPH_COMPILE=0`. The compile
memo trace (`TYPHON_COMPILE_MEMO_TRACE=1`) reports `incremental_hits` as a
subset of exact-cache misses. Reproduce the isolated CPU benchmark using
`cargo test --lib benchmark_incremental_graph_compile -- --ignored --nocapture`.
The default test profile is unoptimized; release and native frame timing
require separate qualification.
The regional demand planner also prepares an ordered dense dependency program
when structural topology is first validated. Per-pass output positions and
contiguous edge ranges reference texture producers or causal checkpoints
directly. External backdrop/static inputs are excluded and duplicate producer
edges retain the original first-input ordering. The reverse solve no longer
resolves graph IDs, repeats structural validation or allocates per-pass edge
deduplication scratch. Pass statistics are accumulated while emitting selected
regions. Geometry, damage, sampling parameters, bounded-region fallback and
propagation order remain unchanged. The prepared program shares the bounded
topology LRU; malformed graphs continue to use the original legacy fallback.
The test-only P3 traversal oracle checks region and diagnostic equality;
`cargo test --lib benchmark_regional_prepared_solver -- --ignored --nocapture`
compares the warmed regional solvers in the same build. Regional remains
opt-in until native visual and timing qualification.
Sustained geometry changes bypass dependency lookup after three consecutive
changed admission hints; stable effects retain their entries. A repeated hint
resumes exact lookup immediately. Region expansion preserves insertion order
and checks duplicates only for output-edge rectangles when the input contains
at least eight rectangles. Interior expansion is linear; clipped rectangles
retain the original duplicate and bounded-region semantics.
Offscreen effect passes restore the composition framebuffer and viewport in
one scene-state transition. They avoid an intermediate default framebuffer
bind, repeated viewport setup and redundant scissor/blend resets. The final
output pass retains its explicit cleanup; capture failure restoration and
texture/VAO cleanup remain unchanged.
Scene command batches (region-native and legacy) track only the immediately
established texture binding, sampling filters, alpha swizzle and exact opacity,
corner and shadow uniform bits. Repeated state is not uploaded again. Each
batch begins unknown and lifecycle/adjusted-wallpaper draws invalidate its
state. Texture bind counters count actual command binds, not draws. Program
selection is queried once for the ordinary uniform locations in each batch.
Both draw loops borrow scene commands for rejection, then copy only the
scalar draw state and the exact whole-quad opacity predicate before mutable
execution. The opaque-region vectors remain with the scene; nested lifecycle
rendering cannot invalidate the independent draw snapshot. No per-command
region cloning or heap allocation is required in these loops.
Single-rectangle clipping now uses the same interior-uniqueness invariant.
A fully contained fragmented region is copied directly; partial clipping
checks duplicates only at the clip boundary. Zero-radius expansion uses
this path. Bounded intersections preserve rectangle order, duplicate counts,
and the authoritative clip fallback for general multi-rectangle intersections.
Frame preparation reuses surface-signature storage, the checkpoint signature
lookup and current causal snapshot command/vertex/opacity-region arenas.
Retained checkpoint snapshots remain independent owned evidence. Presentation
owner mapping is prepared only when scene commands are rebuilt. A bounded
inactive-command arena retains at most 512 pairs of empty buffers and 256 KiB
of their backing storage. Spare buffers expire after 15 seconds without recycling;
active capacities are checked periodically rather than on every frame. The
checkpoint baseline refreshes its independent storage instead of deep-cloning
the current snapshot. Frames with no resolved effects bypass causal snapshot
construction and invalidate the previous causal baseline. Performance snapshots
report checkpoint snapshot builds/bypasses, recycled command buffers, and the
latest reserved bytes of the inactive-command arena (not total snapshot memory).


## Shared window blur

Compatible window blurs share a precomputed backdrop by default.
Set `TYPHON_EFFECT_PRECOMPUTED_WINDOW_BLUR=off` to use the exact per-window
path. The shell's shared backdrop has its own eligibility checks.

Typhon builds the shared backdrop when an eligible window needs it. It caches
the result while the captured scene prefix is unchanged, so a window moving
over a static wallpaper can reuse it across frames. The final composite still
applies each window's corner coverage. Client-requested window blur, custom
material programs, and the resize-stable path keep their own backdrops.

The shared source comes from the scene prefix before the first eligible blur,
or from below the desktop windows when the shell can share it too. A window
uses its exact backdrop when an intervening draw crosses its sampled region
or when its capture depends on an earlier effect. If the shared path exceeds
the Effects resource budget, the renderer can fall back to the exact graph.

## Resize-stable window blur

While a window is resized by its client (a pointer drag of a floating window),
its own blur captures and blurs the whole output instead of a domain around the
window. The blurred texture then depends only on the backdrop, so its retained
identity leaves out the window's region and corner coverage: the drag blurs
once and every later frame composites the window's current slice of the same
texture, as long as nothing below the window changes. The blur stays exact,
including over other windows. The first frame of a drag pays one full-output
blur, and the window returns to its local domain once the drag ends.
`stabilityMissesByInstance` in `astreactl effects retained` names the reasons
an instance still re-blurs.

A retained blur is checked against what changed below it only: a surface's
committed damage when only its content changed, or a command's old and new
bounds when it moved or resized (a window resized away from the dock leaves
the dock's blur cached):
damage drawn above the blur (the window itself, a cursor, a bar) never
invalidates its backdrop. When surfaces below change only their content, the
retained texture drops just the pixels within the blur's sample radius of that
damage instead of being discarded; a frame whose window slice avoids them still
composites from the cache, and a miss re-renders only what its composite needs
into the same texture. `retainedBackdropDamage` counts those partial
invalidations.

### Observational GPU cost model

With `TYPHON_EFFECT_GPU_TIMING=1` and `TYPHON_EFFECT_GPU_COST_MODEL=1`,
the existing asynchronous pass timestamps calibrate a bounded, context-local
cost model. It classifies known built-in shader variants by physical texel
coverage, nominal sampling/write bytes, canonical mode, material stages,
conversion, coverage shape, blur-radius band and rectangle fragmentation.
Nominal bytes are work proxies, not measured VRAM bandwidth or cache misses.
The model uses a fixed rectangle overhead heuristic and an exponentially
weighted rate per class/size band. Predictions require four positive samples
from at least three completed scopes and expire after 120 scope IDs. At most
128 classes are retained. Prediction is taken at submission, before resolving
its timestamps; failed, incomplete, overlapping or disjoint scopes cannot
train. Disjoint resets learned rates. No new timer queries or GPU waits are
introduced; disabled mode does not build features or allocate model history.

The separate `event=effect_gpu_cost` diagnostic reports eligible versus
predicted passes, invalid measurements excluded from both calibration and error totals, measured duration, matched observed/predicted duration,
absolute prediction error, nominal work bytes, physical pixels and trained
bucket count. Replay captures, capture/downsample fusion, custom shaders,
precomputed build scopes and diagnostic replay are deliberately excluded.
The output is a subset of timed effect work, not a whole-frame GPU deadline
prediction. No render policy depends on the model yet. Reproduce synthetic
bookkeeping timings with
`cargo test --bin oblivion-one benchmark_gpu_cost_model_bookkeeping -- --ignored --nocapture`.
Native calibration and release overhead qualification remain separate.

The deadline-shadow path carries submission-time predictions and coverage
counts in the rendered frame statistics through the common synchronous and
asynchronous Atomic settlement. For fixed targets known at admission, it
matches the physical claim, clock generation and presentation timestamp with
the READY owner and KMS window. It compares the predicted subset against
the time from composite start to commit completion and the conservative
serial budget that reserves KMS dispatch. Its hypothetical start is never
later than the original planned start. It does not add effect cost to the
end-to-end render-fence prediction (which already includes effects), infer
whole-frame readiness, modify target ownership, change buffering credits or
drop passes. Late-bound targets and VRR are not evaluated as fixed deadlines.
The opt-in cost-model diagnostic emits `event=effect_deadline_shadow`;
unknown passes and insufficient evidence are explicit. Match GPU and shadow
records by process/run, context_id, scope_id and frame_id, not scope_id alone. This is a retrospective
shadow qualification step, not an active deadline policy.

When GPU timing is active, `event=effect_gpu_timing` reports
`replay_capture_cache_hits`, `replay_capture_cache_full_refreshes`,
`replay_capture_cache_zero_copy_hits`, `replay_capture_cache_update_pixels`,
`replay_capture_cache_domain_pixels`, and `replay_capture_cache_saved_pixels`
for dependency-free persistent Replay captures. Hits count consecutive cache
populations, full refreshes count physical full-domain Replay updates, zero-copy
hits are a subset of hits, update pixels count physical Replay writes, domain
pixels count considered cache domains, and saved pixels are domain pixels minus
update pixels.

Newly admitted dependency-bearing checkpoints can elide their framebuffer
shader-copy when a changed capture layout replaces a resident checkpoint from
the same logical family and the capture is immediately followed by its unique
first Dual Kawase downsample. The logical `SceneCapture` remains in the graph.
Fusion is limited to that downsample and never reuses pixels from the replaced
checkpoint. Its allocated checkpoint stays unpopulated for that frame, so a
stable identity is materialized on the next frame before normal causal
zero-copy reuse can begin.

GPU timing reports `capture_downsample_fusion_candidates`,
`capture_downsample_fusion_executed`,
`capture_downsample_fusion_elided_capture_pixels`,
`capture_downsample_fusion_output_pixels`, and
`capture_downsample_fusion_ineligible`. A fused `SceneCapture` records zero
physical capture pixels. Its first downsample keeps the ordinary
`DualKawaseDownsample` timing, including the additional direct-output sampling
work.

`TYPHON_EFFECT_GPU_STALL_DIAGNOSTICS=1` adds opt-in host submission timings and
one optional GPU-memory sample per Effects graph. It is active only when
`TYPHON_EFFECT_GPU_TIMING=1` is also set. `effect_graph_host_cpu_ns` measures
host wall time across graph submission and timer-query submission;
`total_ns` remains the GPU timestamp interval. Pass host timings are attached
to the same asynchronous pass spans as their GPU timestamps and separate
query-submission time from `execute_pass` time. Diagnostics do not wait for GPU
completion.

When `GL_NVX_gpu_memory_info` is available, the profiler reports approximate
available video memory and eviction counters; memory quantities are in KiB.
Eviction counters are running values and may already be non-zero at the first
sample, which has no eviction delta. These values are telemetry only and do not
control Effects resource budgets or rendering decisions. An eviction caused
during a frame may first appear in the following graph's sample, so native spike
analysis should inspect the spike frame and its immediate neighbors. The
sampling host duration is reported separately as
`gpu_memory_sample_host_cpu_ns`.

`TYPHON_EFFECT_DEBUG_CHECKPOINT_CAPTURE_PATH=blit` forces the diagnostic
framebuffer-blit path. Setting it to `shader-copy` explicitly requests the
preferred shader-copy path while retaining the no-sampleable-output fallback.
When unset, the production default is the same shader-copy preference. Invalid
values emit the existing bounded warning and use that production default.

## Retained window lifecycle effects

`window.minimize` and `window.restore` use the retained lifecycle owner for
Lamp and Squash. The owner freezes the presented client geometry, retained
surface presentation snapshot, server-side decoration snapshot, and any
resolved owned-effect visual source. A reversal transfers that same payload to
a new exact presentation identity, keeps the active effect family, and starts
from the current semantic progress. Ownership retires only after the matching
retained identity is represented in a rendered frame and acknowledged by
physical presentation. Restore samples suppress the canonical live root until
that acknowledgement.

Squash maps semantic progress `p` from normal (`0`) to minimized (`1`) and uses
`q = clamp(p, 0, 1)^3`. The presented client rectangle is the component-wise
linear interpolation from the retained presented client rectangle to the
taskbar or dock icon rectangle by `q`; opacity is canonical opacity multiplied
by `1 - q`. Restore reverses the same progress and mapping, which yields an
OutCubic visual recovery. The complete retained visual, including subsurfaces,
frozen SSD, and a frozen resolved-effect source, receives that same affine
transform. Squash draws retained primitives as textured quads and does not use
Lamp's nonlinear mesh. Its base duration is 250 ms before global speed scaling.

The animation catalog advertises `minimize.squash` only when the active GLES
renderer has qualified its textured lifecycle path. The KDE preset selects
Squash for minimize and restore; Astrea continues to select Lamp. If no valid
taskbar or dock anchor is available, Squash admission fails and the window
follows the existing immediate lifecycle fallback.

## Resize morph

`geometry.morph` is an opt-in effect for `window.resize` and `window.maximize`;
no preset selects it. While the window changes size, its old content dissolves
into the new one through a blur that widens and then narrows again.

The geometry track owns the motion: a spring that carries `window.resize` 1.5 %
of the way too far and back, and one of the same pace without overshoot for
`window.maximize`. The compositor adds a `ResizeMorphSample` per frame with the
time since the start, at the slot's animation speed, and the blur runs on that
clock rather than on the distance covered: it is full from 80 to 180 ms, the
contents swap under it, and the window is sharp at 360 ms. On the first sample the renderer still holds the
previous frame's commands and textures, so it draws the old window from them.
That includes the import of a buffer the client has destroyed meanwhile, as
toolkits do on every resize: it stays until the frame's resources are reconciled.
Each following frame renders the live window off screen, mixes the two and runs
a dual Kawase blur whose depth follows that clock, the window's size and how
much a side changes: under 160 logical pixels the blur is weaker. The
window's own commands stay in the scene at zero opacity, and one quad shows the
result. Textures are released when the morph ends. A window that was not on
screen, or that does not fit the texture limit, is drawn directly.

Both contents are stretched to the window's passing size, so what sits at the
same place in the two melts together. The blur is at its strongest for most of
the way and lifts as the window arrives at its real proportions, so neither
content is seen sharp and stretched. The frame around the content (titlebar,
client shadow) keeps its thickness, and the client's rounded corners their
shape.

With the effect on `window.resize`, a size the client picks for itself (a
calculator opening its scientific keypad) is animated too. Sizes that answer a
configure are not, so dragging an edge is unaffected; neither are tiled windows
or a client that resizes three or more times in a row within 100 ms gaps, which
is animating its own size.

## Color and alpha

Captured output is decoded from output-encoded sRGB once at the first effect
stage or blur downsample. Effect math and intermediates use linear sRGB, and
the final composite encodes once at the output boundary. The first milestone
does not advertise HDR or color-management capability and does not qualify
wide-gamut or scRGB behavior.

Effect textures preserve the renderer's premultiplied-alpha contract. Local
color stages preserve coverage, mask stages select normal or inverted alpha,
and blend stages apply bounded opacity with source-over/add/multiply/screen
modes.

## Live tuning without a restart

Two development tools change the look while the compositor runs.

`bin/typhon-tune` edits the global material through `material.config.get` and
`material.config.set` (it uses `astreactl call`, which sends any control method
and prints the JSON result):

```bash
bin/typhon-tune                       # show the effective material
bin/typhon-tune blur=0 passes=1       # about one pixel of blur
bin/typhon-tune contrast=0.89 vibrancy=0.17 brightness=1.1
bin/typhon-tune blur=auto             # drop an override
bin/typhon-tune reset
```

Brightness and contrast (0..2, one is neutral) and vibrancy (0..1, extra
saturation) fold into the builtin material's color matrix. The effect shaders
blend in the encoded values, not in linear light.

### Acrylic

`acrylic` (0..1, zero is off) turns the builtin material into an acrylic: a blur
of about 30 px, a quarter more saturation, a luminosity blend towards a grey,
a tint of that same grey, and grain. `acrylicTone` (0..1) is the grey: 0.17 by
default for a dark theme, about 0.95 for a light one. The compositor does not
know the theme, so whoever turns the acrylic on sets the tone; Settings does.

The luminosity blend and the tint are affine in the color, so they fold into the
material's color matrix: no extra node or pass, and terminal fusion still
applies. The wider blur is one Kawase level deeper than the default. While it is
on, the Glass-Frosted position has no effect; explicit `blur`, `blurPasses`,
`saturation`, `vibrancy` and `noise` overrides still win. Surfaces that ask for
a fixed blur depth keep their depth and get the acrylic colors.

```bash
bin/typhon-tune acrylic               # full strength, dark tone
bin/typhon-tune acrylic=0.6 tone=0.95 # lighter, for a light theme
bin/typhon-tune acrylic=auto tone=auto
```

Shader overrides replace a built-in effect shader from a file. Put
`<name>.frag` in `~/.config/AstreaOS/typhon/shaders/` (or in `$TYPHON_SHADER_DIR`).
Typhon writes the current sources there as `<name>.default.frag` to start from.
Names: `downsample_linear`, `downsample_fused_capture`, `upsample`,
`upsample_canonical`, `copy`, `normalize`, `composite`, `composite_terminal`,
`composite_terminal_canonical`, `composite_terminal_glass`, `fragment`, `fragment_canonical`, `mask`, `blend`.
The liquid glass lives in `composite_terminal_glass`, and in `composite` when
terminal fusion is off or not possible. A saved file is recompiled within a
quarter second of the next effect frame (move the pointer or touch a window to
force one); a source that fails to compile is reported on stderr and the running
program keeps going, and deleting the file restores the built-in one.

## Trusted local configuration

The versioned JSON manifest is parsed off the draw path with strict unknown
field rejection. It is capped at 1 MiB, effect names are bounded, programs and
nodes use bounded typed IDs, and custom shader files must be regular files
resolved below the explicitly supplied trusted root. Relative paths containing
absolute, parent, root, or prefix components are rejected. Shader source is
bounded by the effect shader-source limit.

Definitions include working space, alpha mode, frame demand, failure policy,
outsets, nodes, output, and typed parameters. Parameters carry a type,
default, optional scalar or component-wise vector bounds, and an impact
classification:
`UniformOnly`, `Footprint`, or `Structure`. Built-in and custom assets are
published as immutable registry generations. A reload compiles every changed
trusted shader before publication; a failed generation leaves the previous
generation active.

Trusted v1 manifests accept only `UniformOnly` parameters. `Footprint` and
`Structure` remain internal classifications reserved for a future version that
can recompute graph damage or topology from parameter changes; they are rejected
with a typed configuration error today.

The reserved `system.*` namespace and the built-in `system.background_blur`
program are owned by Typhon. Their program and internal shader-module IDs
cannot be overridden by a trusted manifest. V1 supports `OnDamage` and
`Continuous` frame demand; `Manual` is rejected until a manual trigger API
exists. The only advertised failure policy is `passthrough`; `disable-instance`
is rejected in v1. Protocol mutation is provided for `Float`, `Vec2`, and
`Vec4`; `Vec3` and `Int` remain trusted-default-only and are not protocol
mutable in v1.

`StaticTexture` remains an internal IR shape so a future bounded immutable
trusted-asset table can be added without changing the effect IR or shader ABI.
It is explicitly unsupported in v1: validation and registry publication reject
any program that requires it with `UnsupportedStaticTexture`. No blank or
fallback texture is allocated, and the semantics are never silently degraded.

## Global material programs

The Trusted Effect Registry contains every valid trusted-local named effect.
The Material Program Catalog is a qualified subset for global background
material selection. A catalog candidate must already be validated, use
`OnDamage`, read at least one `Backdrop` source, avoid `TargetContent` and
`StaticTexture`, and declare only `UniformOnly` parameters. Valid trusted
effects that do not meet these material-role rules stay in the trusted
registry and are omitted from the catalog. Continuous effects are not global
material programs in this phase.

`system.background_blur` is the first catalog entry and the default and
fallback program. Trusted-local entries follow in stable name order. Catalog
responses expose only the stable name, origin, schema signature, and parameter
count; they do not expose program IDs, graphs, shader source, or shader paths.

`material.program.get` reports the requested configuration separately from
the effective program. If a persisted request disappears from a trusted
registry generation or becomes unqualified, Typhon temporarily resolves it to
`system.background_blur` and reports `missing` or `unqualified`. The requested
name remains persisted and becomes effective automatically if a later
successful generation restores its qualification. A failed registry reload
keeps the previous generation and its effective selection.

The semantic `ext-background-effect-v1` client still requests only a blur
assignment. For each visible assignment, Typhon supplies the globally
effective material program, manifest parameter defaults overlaid with valid
persisted overrides for the matching schema, and that program's frame demand
to the existing effect renderer. A stale or invalid persisted override set
falls back to the complete manifest defaults and remains stored for a later
matching schema. Selecting a program or changing its parameters without a
visible blur assignment creates no effect instance. Phase 2A
`MaterialConfiguration` remains separate and continues to update the built-in
program while a trusted-local program is selected.

## Custom shader ABI

Trusted GLSL ES 3.00 assets export:

```glsl
vec4 typhon_effect_main(TyphonEffectContext ctx);
```

Typhon owns `main()`, the vertex shader, the primary sampler, context uniforms,
precision, output, and reserved names. The context is value-only and supplies
texture size, content rectangle, output size, scale, time, delta, and normalized
UV. The fields have these exact meanings:

- `ctx.texture_size` is the physical pixel dimensions of the primary effect
  input texture.
- `ctx.output_size` is the physical pixel dimensions of the current compositor
  output, not the region-local stage texture.
- `ctx.scale` is the actual output scale metadata.
- `ctx.content_rect` is the primary effect/input domain in output-space
  coordinates (`x`, `y`, `width`, `height`).
- `ctx.uv` is normalized to the current stage texture, and `ctx.time`/`ctx.delta`
  are compositor-owned monotonic seconds and bounded frame delta.

Multi-input normalization maps each source's output-space domain into the
primary stage domain. Pixels outside a source domain are written as transparent
black, and normalized validity covers the consuming stage's declared sampling
footprint without forcing full-output work. Trusted stages sample the primary input with `typhon_sample_primary(ctx.uv)`
and bounded auxiliary inputs with `typhon_sample_aux(index, uv)`; the fixed
sampler ABI is `u_typhon_primary`, `u_typhon_aux0` through `u_typhon_aux7`, and
`u_typhon_aux_count`. Declared typed uniforms are bound from the validated
parameter block. Shader bodies cannot define `main()` or collide with reserved
ABI declarations. The runtime also compiles and links a representative wrapper
inside a real GLES 3 context at the renderer boundary.

Trusted custom GLSL is responsible for returning finite, normalized
premultiplied SDR color. Typhon's built-in stages sanitize non-finite values,
clamp alpha to `[0,1]`, keep RGB within the premultiplied alpha range, and use
piecewise sRGB conversion that never evaluates `pow()` on a negative base.

The production loader uses the fixed per-user manifest
`$XDG_CONFIG_HOME/AstreaOS/typhon/effects.json`, falling back to
`$HOME/.config/AstreaOS/typhon/effects.json`, with that `typhon` directory as
the trusted shader root. Startup load and the explicit `astreactl effects
reload` command both prewarm the candidate generation before publication;
invalid candidates leave the previous generation active.

## Damage, presentation, and fallback

Effect source sampling expands capture dependency damage; zero-footprint local
stages do not expand it. Disjoint damage rectangles remain disjoint where the
region limit permits, and effect transition damage is identity-based so an
unchanged static effect does not dirty itself every frame. Continuous effects
request localized compositor-owned frame demand.

A partial frame never changes pixels outside its repaint. The surfaces above a
blur anchor are replayed only inside the repaint, so a composite or output
post-process pass whose executed region extends past it (a composite region
wider than the repair, or an overflow fallback to the instance's whole
influence region) would show the backdrop without the window above it. Those
pixels are captured before the graph runs and restored afterwards, the same
way extra scene work is preserved. Without this, a translucent blurred window
such as Zen showed the wallpaper over part or all of its content until a later
frame repainted it.

A successful trusted registry reload invalidates presented effect history and
queues one compositor-owned redraw. `OnDamage` effects remain one-shot after
that refresh, `Continuous` effects keep their existing cadence, and failed
reloads leave both the active generation and redraw state unchanged.

Any visible pixel-modifying effect requires composition, so Direct Scanout is
rejected with `effect_requires_composition`. Removing the effect invalidates
the relevant presented history and allows Direct Scanout recovery through the
existing planner. Explicit sync, KMS, pageflip, and buffer-lifetime ownership
remain outside the GLES graph executor.

Graph, resource, shader-availability, and execution failures fall back to the
legacy scene path and expose bounded stable diagnostics. They never substitute
a black or transparent frame. A failed graph/shader generation is not retried
on every frame until a new registry generation is published.

## Resource limits and diagnostics

The Effects resource pool has a 128 MiB default hard budget for all pooled
Effects textures. The persistent checkpoint cache has a separate 64 MiB default
soft budget. Graph transient work reserves hard-budget headroom first; the
optional checkpoint cache can be bypassed when either limit would be exceeded.
Idle reusable textures can still be evicted deterministically to make room for
new allocations, and idle size history is dropped on output resize.

Transient release uses a frame-local last-use schedule for larger dense-ID
graphs, preserving texture order within each pass. Small and sparse graphs
use direct traversal without constructing a temporary dead-texture list.
Checked direct texture lookup preserves the sparse-ID diagnostic fallback.
Pressure eviction ranks idle candidates once, retires the selected prefix
in a single pool traversal and preserves the existing tier/LRU/ID order,
budget and retirement notifications. Failed optimized preflight returns all
graph-owned leases before exact fallback. Cache aliases retain their owners.
Reproduce the isolated CPU tests with
`cargo test --bin oblivion-one benchmark_p6_transient_resources -- --ignored --nocapture`.

Set `TYPHON_EFFECT_RESOURCE_BUDGET_MIB` to override the hard budget and
`TYPHON_EFFECT_CHECKPOINT_CACHE_BUDGET_MIB` to override the checkpoint soft
budget. Values must be positive integer MiB. A missing value uses its default;
an invalid, non-Unicode, zero, malformed, or overflowing value emits a warning
and uses that variable's default. If the requested checkpoint budget exceeds
the effective hard budget, Typhon warns and clamps it to the hard limit.
Typhon does not automatically size either budget from VRAM yet.

The 128 MiB default does not qualify Effects graphs broadly for 4K. The tested
fullscreen-blur graph estimate is 82,944,000 bytes, which is below this hard
cap, but other graph shapes and workloads are not covered by that result.

The shader cache is bounded and prewarms built-ins and trusted custom programs
at a safe GL boundary. Context teardown clears shader programs, effect
textures, scratch FBOs, and effect quad objects.

Per-frame native performance fields include visible/executed/failed effect
instances, graph pass and peak-live counts, allocated capture-texture pixels,
executed capture-region pixels, capture/output pixels, blur pass counts,
resource allocation/reuse/eviction counts, GPU-cache bytes, and a stable
effect failure reason. Allocated capture pixels are physical texture area;
executed capture pixels are the physical target area covered by the demanded
capture rectangles. GPU pass timing pixel fields remain bounded effect-space
region areas. `CompiledFrameGraph::explain()` provides a deterministic compact
graph description without shader source or uniform values.

## Capability and qualification status

`ext-background-effect-v1` and `astrea_effects_manager_v1` are constructed only
when `RendererProtocolCapabilities.background_effect` is true. Color management
remains disabled in the default capability profile. The full effects behavior
is deterministic-test qualified; real TTY/DRM hardware qualification at
1920x1080@165, including GPU timings and the native presentation matrix,
remains deferred. See [EFFECTS_QUALIFICATION.md](EFFECTS_QUALIFICATION.md).
