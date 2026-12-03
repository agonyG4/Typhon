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
`wl_surface.commit`, and is evaluated only at final composition. `EffectRegion`
continues to describe coarse work; renderer-independent `EffectCoverage`
describes continuous visual coverage. Coverage does not apply to automatic or
rule-assigned blur, does not broaden the public region, and does not provide
arbitrary paths or texture masks. See
[`wayland/ASTREA_BACKGROUND_EFFECT_COVERAGE_V1.md`](wayland/ASTREA_BACKGROUND_EFFECT_COVERAGE_V1.md)
for the protocol and lifecycle details.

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

Adjacent single-input local stages are fused only in the proven canonical
`ColorMatrix -> Tint -> Noise` order. The unfused graph remains the semantic
reference. Trusted custom fragment stages use a precompiled compositor-owned
program and are never compiled on the frame-critical path.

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
Changed or unproven sources receive a full-domain Replay refresh; these source
caches are never partially updated. Their validity serial and causal baseline
belong to the persistent Effects resource cache and follow the immediately
previous rendered cache state, including unpresented renders. Existing
dependency-bearing framebuffer checkpoint candidates retain admission priority
under the checkpoint soft budget.

## Runtime policy switches

Effect behavior is controlled by environment variables read at startup. The
policy variables accept case-insensitive values; an unrecognized value emits a
warning once and uses the fallback named below. Defaults are the values taken
when the variable is unset.

| Variable | Values | Default | Notes |
| --- | --- | --- | --- |
| `TYPHON_EFFECT_CANONICAL_BLUR_SEMANTICS` | `canonical`, `legacy` | `canonical` | Unrecognized values fall back to `legacy`. |
| `TYPHON_EFFECT_TERMINAL_BLUR_FUSION` | `on`, `off` | `on` | Fuses the terminal Kawase passes. Unrecognized values fall back to `off`. Disabled while `TYPHON_EFFECT_DEBUG_KAWASE_MODE=full`. |
| `TYPHON_EFFECT_CHECKPOINT_DEPENDENCY_PRUNING` | `on`, `off` | `off` | Newer path, off by default. Unrecognized values fall back to `off`. |
| `TYPHON_EFFECT_DEMAND_PLANNER` | `legacy`, `regional` | `legacy` | Unrecognized values fall back to `legacy`. `astreactl effects planner legacy\|regional` switches it at runtime. |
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
