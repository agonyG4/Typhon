# GPU efficiency — wallpaper damage (2026-12-01)

Phase A consolidated check and focused tests passed (105 invocations).
Extend existing opaque-coverage subtraction to scene changes only
when authoritative scene damage is available: union the exposed
wallpaper with the independently computed scene transition. Never
narrow the scene's own damage. If already full, skip subtraction.
Retain full fallback for effects, lifecycle, capture, preview,
unknown wallpaper source and unproven scene transitions. Retain
physical journal fallback for changed scene keys/queued predecessors.
Reject nonidentity surface alpha explicitly.

Distinguish source-layer/presence changes from normal texture handle
rotation. A source change creates full damage debt until the exact
current revision presents; older queued frames cannot clear it.
Keep debt visible on ordinary output draws after provider disconnect.
No change to color adjustment full invalidation or effect causal
revision. Add source-debt and regional union tests. Qualify buffer
age and live wallpaper behavior before release. No measured saving.


## Adaptive scratch residency

An exact-key scratch checkout reused across distinct activity frames
earns a short (eight active epochs, including its last use) warm
retention window. One-off resize sizes still follow the original
two-epoch policy. At warm trim the additional idle allowance is
min(hard_budget / 8, 32 MiB): 16 MiB at the default 128 MiB budget.
No increase to the hard cap, no change to pressure eviction order,
no change to cold reclamation after 10 seconds, no active or persistent
lease reclamation. Reset evidence when a lease changes purpose or
epochs wrap. A bounded retention scan avoids unnecessary immediate
warm trim requests. Pressure candidate selection uses min instead of
allocating and sorting all candidates for each eviction.

## Granular causal invalidation

The existing causal prefix damage analysis now subtracts coverage
overwritten by later unchanged, ordinary opaque surface draws. Match
the exact source and drawing identity, require known surface source,
full opacity and no shadow/corner masks. Clip and round cover inward.
Only process small regions and subtract one exact rectangle at a time;
complexity fallback overestimates damage. Unknown identity still
returns None. Prior/later effects retain independent dependency
damage, and the capture-cache unchanged-prefix and shared-backdrop
proofs are not weakened. This improves retained blur eligibility
without enabling the experimental regional-dependency flag or
assuming wallpaper damage equals visible output damage. Full-output
repaint fallback with effects remains conservative. Add wallpaper
occlusion and scratch reuse/byte-cap/cold tests. Hardware qualification
and comparative measurement remain pending.


## Static review

Check provider-discovery loss: an output request can omit wallpaper_output
after the daemon disconnects. Carry outstanding revision debt through
ordinary draws even when the provider is no longer renderable; never
acknowledge from preview/capture paths. The scene capture index builder
uses the same ordinary-prefix boundary as the causal planner, so stable
opaque coverage is within the replay. Capture-specific unattenuation
or unclipping cannot make the proven opaque/clipped region smaller.
Retain independent dependency checks, no broader cache promotion.
The extra scratch allowance only applies during warm idle retention;
pressure eviction and cold trim can reclaim the recurring entries.
No hard budget increase or persistent lease lifetime change.


## Second review

The first consolidated battery passed 107 test invocations (four
ignored in the wallpaper suite). Narrow the new opaque overwrite
proof: require a whole-quad opaque promise, not partial client
regions whose linear-filter edges may mix alpha. Also gate on absence
of replacement composites in both the current and promoted previous
effect graph; ReplaceSurface may skip the ordinary command whose
coverage otherwise authorized subtraction. Persist the graph gate
with the existing causal baseline, and keep original damage logic
if the gate fails. Tests cover disabled proof and partial opacity
coverage. Existing display damage/capture and dependency semantics
are otherwise unchanged. Scratch retention remains bounded by the
hard pool budget; the extra allowance is a warm-trim limit, not a
promise that instantaneous idle bytes never exceed it. No release or
live hardware benchmark.


## NVIDIA qualification and live baseline

Second-review check passed. All 107 targeted test invocations passed,
four wallpaper tests ignored. Forced NVIDIA EGL vendor/device,
eglinfo identifies GeForce RTX 3060 Ti. Candidate test executable
oblivion_one-b0314d081cf81068: scratch_gl 6/6, retained_outputs 9/9,
checkpoint_causal_gles 12/12, wallpaper 40/40 (4 ignored).
Total 67 successful invocations on the NVIDIA-forced test path
(includes pure logic tests within these filters, not 67 GPU workloads).

Live baseline (existing release SHA256
3f203f3309fbb7b6c6220c920669e8d81ef04c5a07833de702afc102e54e9a13):
15.13 s, 166 partial frames, 0 full, 1112.078 us mean CPU render,
2.578% of one CPU core, 9 scratch allocations, 3809 reuses,
10 warm reclaimed textures (66583296 estimated bytes), pool 60.99 MiB,
median GPU utilization 6%, median total GPU memory 548 MiB.
Mixed desktop; not a controlled animated-wallpaper benchmark.
Raw samples in Aether Typhon-target/gpu-qualification-baseline-session.json.
Driver-specific logs gpu-qualification-nvidia-*.log.

Existing release backed up in
~/.local/state/typhon-dev/oblivion-one-before-gpu-3f203f33.
No new release/restart/commit. Working tree still contains parked DRM
work and independent native wallpaper worker changes. Original parked
patch under /tmp no longer exists. Do not ship the mixed tree merely
to obtain an A/B. Separate those changes before release qualification.
No measured candidate live GPU savings yet.

## Post-restart renderer investigation

Historical three-run comparison, 1800 client frames per release:
old 2175 renderer samples, weighted mean 384.650 us; new 1938,
395.409 us (+2.80%). Accumulated render elapsed per client frame
464.785 -> 425.723 us (-8.40%). Full repaints 680/2175 -> 9/1938;
repair pixels per render 990894.8 -> 510537.5. Allocations 102 -> 158
(4.69 -> 8.15 per 100 renderer samples); warm retirements 102 -> 146,
retired estimated bytes 20290848 -> 33419664. No pressure evictions
in either measured set. Workload and concurrent code changes prevent
causal attribution to adaptive residency or incremental geometry.

Additional 1800-frame vkcube with 15 s render-thread perf sampling:
1453 samples, none lost; malloc 1.72%, cfree 1.31%, graph runner
closure 1.24%, pipeline render 1.17%, clock_gettime 0.96%, legacy
execution demand 0.62% self samples. Mixed desktop telemetry 2181
renders, 675.305 us mean, 81 allocations, 46377 reuse, 75 warm
retirements, 213027336 estimated bytes retired, 0 pressure evictions,
71.817 MiB final pool, 0 KMS rejections. Not a controlled repeat.

Source audit: exact-size scratch keys and immediate warm trimming
on new size can churn; cross-frame recurring protection lasts eight
activity epochs, not a fixed elapsed time. Existing HEAD scratch_gl
maintain_scratch drops both reusable FBO objects on any retirement,
regardless of actual attachments. Prefer narrowly scoped attachment
tracking and detach/delete only when necessary, including pressure
retirements; preserve GL state and physical lifetime. Test bounded
warm retention with recurring workloads before changing policy.
Measure pool and FBO churn independently. No code changes, release,
restart or commit during this investigation. Raw data in Aether
Typhon-target/render-investigation-* and incremental-live-vkcube-*.


## P0–P3 follow-up

P0 track both reusable FBO attachments by physical pool ID. On
retirement detach matching attachments with DRAW binding restoration;
keep both FBO names, never touch an unrelated attachment or READ binding.
Applies to warm/cold, pressure, explicit cleanup and destruction.
Drain evictions even when checkout returns an error.
P1 retain recurring exact-key scratch for eight active epochs OR 250ms
since last scratch use, within unchanged adaptive byte allowance.
Timestamp is shared per activity frame. Cold trim and hard budget
remain unchanged; clear timestamps on purpose change/wrap.
P2 rate-limit allocation-miss warm trim to 16ms since the last warm
batch, except at >=75% projected budget occupancy. Do not slide already
armed earlier deadlines, skip repeated stale scans when a sufficient
deadline is armed. Existing 5ms continuation and 10s cold idle retained.
P3 borrow immutable global replay work instead of copying; use inline
eight pending capture IDs with spill and avoid cloning prior work just
to check shrinkage. Preserve error diagnostics and suffix demand.
P4 check and targeted tests; qualify against the same synthetic and
live workload before attributing performance gains.

P4 preliminary: cargo check passed (57.71 s); diff whitespace check
passed. Standalone rustc probe compiles the actual scratch residency
state machine and drives 600 synthetic miss frames 6ms apart:
600 immediate warm batches versus 200 with the 16ms coalescing policy;
600 with urgent pressure bypass. Recurrence at 16 epochs / 96ms is
protected by the new time grace, not by the previous epoch-only rule;
expires at 251ms in the probe. This isolates scheduling policy, not
actual pool allocations or GPU cost. Raw probe source, executable and
log in Aether Typhon-target/pool-followup-policy-probe*. No release or
restart. Full test build/driver regressions and live A/B require completion.
