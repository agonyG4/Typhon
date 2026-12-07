# Presentation regression and requalification

Direct Scanout has completed project hardware qualification and is qualified
for production automatic use; `OBLIVION_ONE_DIRECT_SCANOUT=auto` is the default.
That project-level qualification does not qualify any candidate at runtime.
Each candidate remains untrusted until semantic analysis and the authoritative
backend path accept its exact `DirectPlaneValidationKey`, required KMS
`TEST_ONLY`, real submission, and pageflip ownership conditions. The validation
cache can reuse evidence only for an identical key; there is no global sticky
"current candidate qualified" flag. Candidate blockers, validation-cache
counters, TEST_ONLY/submission counters, and pending/active/runtime state are
the current diagnostics. A failed proof falls back to composition.

The current production attempt also requires effective KMS worker transport
and a present worker handle, plus the explicit Atomic EGL/GBM scanout path. The
runtime feature state additionally requires a healthy worker and an active
native output session. With worker `off`, Legacy KMS, or `auto` degraded to
synchronous KMS, normal composition continues safely and Direct Scanout remains
configured but is not attempted. The KMS worker doctor entry reports worker
startup degradation.

This procedure is for regression and hardware requalification of that
production default. The canonical matrix values are `off` and `auto`.
`experimental-auto` remains a deprecated compatibility alias for existing
launch scripts; new procedures should use `auto`.

Direct Scanout presentation-property qualification uses the stable WindowGroup
`SceneNodeId` for active, canonical, and physically presented Geometry/Opacity
state. `root_surface_id` remains the current render/input/frame adapter and is
preserved in immutable physical evidence, so an XWayland backing replacement
does not make previously presented nonidentity state disappear before the new
identity frame is physically shown.

The reproducible matrix tool is:

```bash
bin/qualify-presentation --dry-run
```

It prints the sequential matrix across direct policy (`off`, `auto`), triple
buffering (`off`, `auto`, `force`), and cursor
scheduling (`auto`, `piggyback`, `software`). Every combination has a distinct
phase label. No result is considered a qualification until it has been run on
a real TTY with the same hardware and driver.

For a live run, provide the command that owns one session:

```bash
OBLIVION_ONE_QUALIFY_COMMAND="$PWD/bin/start-oblivion-one-tty" \
  bin/qualify-presentation
```

Each phase writes bounded, labeled artifacts under
`~/.local/state/oblivion-one/qualifications/<timestamp>/`, including the
session log, trace placeholder, metrics placeholder, environment snapshot,
and summary. The summary reports trace drops when the running compositor emits
that metric. Each phase explicitly selects its Direct Scanout policy. Adaptive
Sync and tearing qualification remain independent and must be selected
explicitly for the live phase being run.

## Adaptive Sync Phase 1 qualification

Adaptive Sync uses `OBLIVION_ONE_VRR=off|auto|on`. `off` never requests it;
`auto` requires the compositor's solitary-fullscreen candidate; `on` requests
it for a capable Atomic output path. Capability comes from the live DRM
connector `vrr_capable` property being nonzero and the CRTC `VRR_ENABLED`
property being present. Sysfs may be recorded as a cross-check but cannot
override those DRM properties. Legacy KMS is not VRR capable.

For each live TTY/DRM run, record the configured policy, connector and CRTC
property observations, output/DRM generation, effective mode and blockers,
submitted mode, and matching pageflip-confirmed mode. Confirm that the initial
state sets `VRR_ENABLED=0`, that every Adaptive transaction includes the exact
requested VRR state in both TEST_ONLY and real requests, and that shutdown and
session recovery restore the value captured during discovery. A pageflip
confirms only that the KMS request was committed; it does not prove that a
physical monitor changed its refresh interval on that frame.

Unit tests cover property discovery, request parity, transaction ownership,
fallback, confirmation, and restoration. They do not qualify a real driver or
monitor. A real TTY/DRM qualification must separately exercise `off`, `auto`,
and `on`, fullscreen entry/exit, modes with a cursor and plane activity,
TEST_ONLY and real-submit rejection fallback, session suspend/resume, and
shutdown restore on the target kernel, driver, connector, and monitor.

Phase 1 deliberately keeps Adaptive Sync on conservative `ReactiveDouble`
pacing. Further VRR scheduler and final hardware qualification work is
intentionally deferred while the project waits for the required NVIDIA driver
support on the Astrea/Typhon target hardware. This target-hardware qualification
hold does not disable or remove Phase 1. Fixed-refresh VSync, Direct Scanout,
Async/tearing, FIFO, Commit Timing, Predictive O1, and presentation-feedback
ownership remain independent and must continue to pass their existing tests.

Each live phase must exercise and inspect:

- an idle-to-visual frame and sustained fullscreen cadence;
- `kernel-submitted + prepared`, and in worker mode
  `kernel-submitted + worker-queued-next`;
- Direct Scanout steady state, rejection, exit to composition, and re-entry;
- hardware cursor piggyback, cursor-only commits, and software cursor damage;
- callback, feedback, release, queue-overflow, duplicate-settlement, and
  invariant counters;
- render/GPU-ready, scheduler wake, worker queue residency, worker submit-wake,
  Atomic ioctl, submission-budget, ready-wait, submit-to-pageflip, and target
  slip timing.

The authoritative pipeline log is `native.presentation_pipeline`. It reports
the configured policy, effective mode, exact capability/blocker, current
primary, kernel-submitted owner, worker-queued-next owner, prepared owner,
future-primary depth, free compositor slots, direct state, force-unavailable
blocker, and ledger ownership cross-check. Future-primary depth must never
exceed two and explicit compositor slot capacity must remain three.

For explicit Atomic output, the shutdown summary separates total Atomic
submissions from the synchronization path: `atomic_in_fence_submissions`
counts Vsync submissions carrying the primary-plane `IN_FENCE_FD`, while
`async_userspace_fence_submissions` counts Async submissions whose render fence
was waited in userspace and was intentionally omitted from the Atomic request.

The required application matrix for a real TTY/DRM qualification is Palworld,
Steam UI/popups/fullscreen launch, Firefox, Kitty move/resize, and one
additional Vulkan game. Unit tests and `--dry-run` output are not real hardware
qualification.

## Near-ceiling VRR preparation overlap (experimental)

The traced 165 fps workload spent up to 5.756 ms (p95) between
surface publication and render start, while the 120 fps workload spent
0.144 ms. This motivates overlapping preparation with one submitted primary,
not queuing two KMS primary commits. The existing fixed-target O1 path
must not be reused for VRR.

The pure `VrrOverlapIntent` contract is implemented in `native/vrr_window.rs`.
Its provisional admission band is a fresh stable owner interval within 10%
of the mode period; admission additionally requires confirmed AdaptiveSync,
a submitted variable composited predecessor, healthy worker, an available
third slot, a new owner frame, no prepared or queued successor, and no
interactive or timed work. An intent owns no physical target or KMS permit.
It can only bind after the exact predecessor (output, output generation,
transaction, pageflip token, clock generation and opportunity) completed
and the authoritative presentation clock identifies its next opportunity.
It uses the actual pageflip timestamp as the VRR anchor, never a prediction
or fixed-grid successor. An intervening opportunity invalidates the intent.

The native swapchain and transaction ledger now support `DeferredVrr`
preparation and exact predecessor binding. The swapchain checks the submitted
variable predecessor and the third slot; the ledger cannot mark an unbound
VRR frame READY, QUEUED or SUBMITTED. Binding preflights both physical and
protocol ownership before changing either, retaining the framebuffer, fence,
frame batch and transaction identity. The worker and synchronous submission
paths reject unbound reservations.

The guarded VRR render-ahead path is enabled by default
(`OBLIVION_ONE_VRR_RENDER_AHEAD=off` restores reactive-only preparation).
Both synchronous rendering and the Atomic Render Worker can prepare an
overlapping successor; KMS worker transport remains required. NVIDIA
165 Hz hardware qualification exercised 547 overlapping reservations,
including 172 whose render worker completed after the predecessor pageflip.
All 547 bound successfully. This qualifies the tested ownership path,
not a universal latency improvement or every hardware configuration.
A new owner commit with stable near-ceiling cadence can obtain preparation
capacity of two, while ordinary adaptive buffering credit remains one.
The scheduler never allows a second queued primary for the variable owner.
Hardware qualification showed that unconditionally preparing early at 165 Hz
could move roughly 5.8 ms of waiting from before rendering to READY residency,
without lowering end-to-end latency. Admission now also requires four
near-ceiling physical primary intervals and the exact predecessor anchor.
The recent measured render p90 must be at least 250 us; predicted remaining
time (upper observed interval plus 250 us margin) must fit within render p90
plus 250 us, capped at one third of a mode period. Expired/unstable anchors
fall back to reactive pacing. These provisional bounds authorize preparation
only, never a physical target or timer. Trace cost_qualified/cost_rejected
to verify the gate and compare with the original experiment.
The pageflip path rechecks confirmed mode, policy, exact qualification and
commit timing before atomically binding swapchain, ledger and pacing metadata.
The bound variable reservation retains its overlap origin and is revalidated
again immediately before worker admission. An invalid successor is abandoned
through the existing safe READY retirement and fence recovery path.
Demand evidence survives queued repaint admission until a synchronous render
completes or an asynchronous render is dispatched. Consume the dispatched
owner receipt before returning to the reactor, not the newer owner receipt
which might arrive while the worker is executing. If worker completion
precedes the exact predecessor flip, its successor remains READY-unbound
until pageflip settlement. If the predecessor flips first, worker settlement
binds only after handing the physical frame to the READY pacing owner and
checking the qualified predecessor anchor, generation, exact opportunity,
current policy and ownership. A failed binding safely abandons the frame
and recovers or arms the existing fence-backed suspended owner. The normal
pre-submit revalidation still applies; no new KMS credit or fixed target
is created. Worker VRR preparation does not increment fixed O1 unbound-ready
counters. The late completion path emits bound_after_worker_completion or
abandoned_after_worker_completion. Overlap trains on exact compositor-side commit receipt timestamps;
if a delayed publication cannot be matched to its receipt, the estimator
resets rather than using scene observation time. Secondary hold and cursor
prediction retain their independent cadence. KMS worker events already reenter
presentation planning; the wake planner deliberately does not poll speculative
overlap. Collect `native.vrr_render_ahead` events (prepared, bound, abandoned,
abandoned_before_submit) when perf logging is enabled. Overlapped render
wall time is not a measured end-to-end latency saving. The default retains
all admission and last-mile revalidation gates. Further cancellation,
cursor, other-GPU and latency qualification remains useful.

Live presentation traces also export `vrr_frame_timing` per composited
variable primary, keyed by transaction and output. This event preserves actual
render start/end, sync-file fence timestamp and exactness, worker queue and
ioctl times, the phase-free VRR anchor/window, overlap provenance, bounded
pageflip uncertainty and physical validation status. A missing fence or
unbounded timestamp is JSON null, not a synthesized zero. Use only exact fence
timestamps and valid bounded pageflips for GPU/KMS latency decomposition.
Fence completion measures output readiness, not isolated GPU execution time.
No fixed target/deadline is invented. The event is emitted only with
presentation tracing. Submitted variable primaries retain the timing FD but
do not register a dedicated timing wake: confirmed pageflip settlement
samples it nonblocking and accounts for exact sync-file evidence once.
Without an exact timestamp, the estimator uses render-return timing rather
than training on the late observation's display wait; trace quality remains
approximate or unavailable. Fixed pending deadline observation, READY async
readiness, acquire/release and suspended-ownership recovery keep their
existing wake registrations. No submission fence or buffer ownership changes.

Before enabling by default, run A/B captures at 60, 120, 150, 155, 160 and
165 fps with stable and varying cadence, policy changes, cursor motion,
GPU load and output lifecycle changes. Compare publish-to-render latency,
commit-to-present p95/p99, frame drops, CPU/GPU cost, and actual primary
queue depth. The lower-rate VRR path should not change. No added periodic
wake or synthetic frame is authorized by the intent.

## Below-range VRR and LFC qualification

The compositor does not generate repeated primary commits merely because a
pageflip interval exceeds the EDID minimum-refresh period. A variable window
retains its continuous admission semantics below the advertised floor. The
driver may repeat the current framebuffer without a userspace pageflip; a
long gap is not proof of an LFC failure. The DRM sequence may also be
synthesized by the driver, so a plausible sequence delta is not proof of
physical panel refreshes.

On a real TTY, launch the current compositor with
`OBLIVION_ONE_PERF_LOG=1 OBLIVION_ONE_PERF_LOG_EVENTS=native.vrr_cadence,native.output_presentation,native.finish_frame`.
For a 48–165 Hz panel, use a fullscreen application with a controllable,
stable limiter. Record 10–20 seconds each at 20, 30, 40, 45, 48, 60, 90,
120 and 165 fps; repeat near 48 fps and with variable rate, a stationary
cursor, and active hardware cursor motion. Repeat the matrix with Direct
Scanout enabled and disabled (separate sessions), and with VRR off as a
control. Keep the panel mode and driver fixed. Capture a monitor refresh-rate
OSD or independent refresh measurement synchronized with the trace, where
available; do not infer panel frequency from the game FPS counter.

The `native.vrr_cadence` trace distinguishes:

- `pageflip_interval_ns` and `pageflip_gap_exceeds_vrr_floor`: time between
  observed KMS completions, including cursor-only commits.
- `primary_gap_exceeds_vrr_floor`: gaps between primary completions even
  when cursor-only commits interrupt the overall cadence.
- `raw_vblank_sequence_delta`: kernel-provided delta, zero if unknown;
  this is not the compositor's logical sequence.
- `vrr_floor_evidence`: below-floor gaps with unknown, single, multiple
  in-range or inconsistent sequence evidence. The floor classification
  uses a 100 µs nominal tolerance plus bounded clock mapping uncertainty
  (combined uncertainty at most 100 µs), two steady AdaptiveSync observations
  in the same output generation, and never asserts that LFC is active.
  Unbounded or non-forward timestamps break the evidence chain.
  `above_ceiling` and `vrr_above_ceiling_events` distinguish intervals shorter
  than the nominal minimum period (with the same tolerance); these are
  diagnostic only, never scheduler or LFC admission signals.
- Gaps longer than 250 ms are classified as long gaps, not continuous LFC
  samples. Four consecutive below-floor primary intervals constitute a
  sustained below-floor streak (not proof of stable frame pacing).
- `nominal_shortest_interval_ns` uses the smaller of the active refresh
  and the EDID upper limit; the active-mode timing clock is unchanged.
- Below-floor diagnostic counts are collected only when the cadence trace
  is emitted; VRR off control uses `native.finish_frame` and policy traces.
- `vrr_range_floor_events`, `vrr_floor_multi_sequence_events` and
  `vrr_primary_below_floor_events`: accumulated diagnostic counts, not
  missed deadlines. The legacy `service_due` is always false because there
  is no compositor-generated pulse service.

At 30 fps, two refreshes per frame would give 60 Hz; at 45 fps, two
would give 90 Hz. Other integer multiples within the range are possible.
If the OSD fluctuates below the floor despite stable primary intervals,
compare the same GPU/driver/panel in a reference compositor before adding
any driver-specific workaround. Do not enable synthetic commits or new
wake deadlines without evidence of a driver-specific failure, validated
frame ownership, and measured latency/power impact.

## Workspace Slide Phase 1

`workspace.slide` is executable for `workspace.switch`. The Astrea, KDE, and
macOS presets request it for workspace switching; `workspace.window-move`
remains unimplemented. The semantic active workspace changes immediately, and
the frame renderer samples live surfaces from the visible cells along the
continuous workspace path. Workspace motion uses the global animation speed
setting. It does not retain a workspace framebuffer.

Regular workspace content moves by the full logical output width. Layer-shell,
wallpaper, the visible special workspace, and global overlays stay stationary.
Input continues to target the semantic active workspace throughout the
non-interactive transition. Phase 1 declines the slide and performs the
immediate switch when a visible retained lifecycle or WindowExit visual or a
held/DND interaction is active. A fullscreen owner on the path slides like any
other window: an active slide demotes dominant fullscreen composition to
Transitioning so neither participating workspace is culled.
Active slides use conservative full-output damage and block Direct Scanout.

This implementation is not hardware-qualified until the real TTY compositor
has been visually exercised for basic and reverse switches, non-adjacent
traversal, rapid retargeting, blur in both participating workspaces, stationary
shell content, ordinary window motion, special workspaces, fullscreen fallback,
and both Wayland and XWayland clients. Unit tests do not replace that run.

### Direct scanout admission follow-up

A fullscreen EGL probe at 60/120 FPS with VRR auto and 120 FPS with VRR off
reported an eligible scene in nine doctor samples but zero accepted runtime
candidates or framebuffer imports. The per-cycle change detector used to
consume the observed key even while the KMS lane was occupied, and a queued
redraw suppressed reconsideration of an unchanged key with outstanding scene
demand. Reconsider real unpresented scene changes even under queued redraw,
and do not attempt direct admission for a lost candidate. This is independent
of VRR and does not bypass published-scene, allocation, modifier, sync, or
TEST_ONLY validation. The first/last blocker and bitset now preserve individual
scene rejection reasons; legacy bit assignments are unchanged. Hardware
qualification is still required to establish whether this restores scanout
for the probe and whether its VRR cadence improves.

The `direct_admission` live presentation trace event identifies the scheduler
decision and the actual render gate, timing gate and backend outcome for
fullscreen or potential direct candidates. It includes the scene generation,
candidate surface/content identity (null if unavailable), primary scene blocker,
candidate change/eligibility, cursor compatibility and ownership flags. It
has no transaction ID because the pre-admission observation does not own a
transaction. Reasons reflect the existing short-circuit order; a blocked
scheduler decision may not have evaluated later gates. Export only during
explicit tracing, with no extra scene analysis or timing-window calculation.

The instrumented 120 FPS run emitted one FIFO barrier per published frame,
and all 1,847 render decisions across the three 60/120 FPS phases were
blocked by pending/unpublished scene work. Separate unowned FIFO presentation
debt from publication preparation in the scene-work index. An exact matching
published surface/generation/commit may carry its own FIFO obligation through
direct frame-batch capture; it is still cleared only by normal presentation
settlement. Other visible FIFO debt, ready publication, resize/color work,
missing identity and stale generations remain blockers. General preparation
and wake accounting continue to include unowned FIFO work.

### Direct output generation qualification

A live NVIDIA EGL trace showed stable scanout feedback followed by one new
buffer while older buffers remained attached. The mixed pool produced
26.7/27.0 percent zero-copy at 60/120 FPS, with fixed refresh on direct
frames and variable refresh on many composited frames. The direct policy
incorrectly compared the surface's changing render generation to the DRM
output epoch and looked up persistent VRR rejection under that content
generation. Qualify against the physical epoch, capability generation and
confirmed KMS state instead, and query persistent rejection by that same
epoch. Keep format/modifier, allocation, explicit-sync and exact TEST_ONLY
checks. This fixes mode selection only: direct transactions still own fixed
reservations until the ledger, worker, pacing and pageflip paths support
variable direct reservations together. Mixed-buffer admission and feedback
renegotiation still require hardware evidence and separate qualification.

Direct AdaptiveSync and async completion must not train fixed KMS target
outcomes or fixed-target pacing error histograms, even while legacy direct
transactions retain Fixed reservations. Keep real ioctl and submit-to-flip
service observations, and break fixed-target/client continuity at a nonfixed
direct presentation. Generic physical pageflip interval accounting is
unchanged; variable direct reservation ownership remains a separate step.

Direct reservation migration, ownership phase: the direct transaction
constructor accepts only bound Fixed/Variable reservations, with Variable
requiring AdaptiveSync and reactive pacing. Submitted/presented direct
ownership and pageflip evidence retain the exact reservation instead of a
mandatory fixed target. Unbound ownership is rejected without consuming the
lease. The runtime worker admission and physical clock settlement remain
fixed-only at this stage; variable jobs must not be enabled before the
planner and physical validation/recovery are wired together.

### Variable direct primary runtime

Plan an unowned variable opportunity only in confirmed current-output
AdaptiveSync with reactive credit one, no pending primary/fixed target,
no active commit timing or concurrent render. Keep a fixed fallback
option, but select the domain after exact framebuffer/mode qualification.
A variable job carries its descriptor reservation and immediate service
not-before through KMS worker and submitted lease. Its pageflip settles
the variable physical clock; a bounded lower-bound violation retains the
actual hardware ownership, records the failure and anchors conservatively
at receipt time. The existing output-generation VRR rejection mechanism
handles repeated unexplained violations. Client commit timing claims
cannot travel with a variable reservation. The trace event
`vrr_direct_timing` records the window, exact transaction, submission
timestamps, opportunity sequences and validity without fabricating a
compositor render or fence sample. DMA-BUF allocation policy is unchanged.

### DMA-BUF scanout offer lifetime

A candidate hint alone is not allocation-order evidence. Establish the
buffer-id floor only after a live surface feedback resource has queued a
scanout tranche and its done event. Renderer-only/default feedback does not
qualify a surface. Withdraw the floor on hint/surface destruction, loss of
the last scanout feedback resource, or a change of allocation contract
(including physical output generation, plane/device, modifiers and
target-device override). Re-emit an identical wire snapshot once when a
new output lifetime needs a new floor. Keep the floor on duplicate offers
within the same contract, and keep the admission lookup O(1). This is
conservative registration-order evidence, not proof of client allocation
flags or receipt; linux-dmabuf does not acknowledge allocation intent.
Exact mode/layout/import and synchronization gates remain mandatory.

### Direct allocation stability

Retain an existing scanout feedback offer for the same opaque, covering
DMA-BUF source while only transient composition blockers (popup, layer
overlay, content above within the owner tree, effect, or pending work)
are present. Never admit direct presentation from this retention
predicate or activate a new offer from it. Withdraw on structural
blockers, source change, or disabled policy. Mixed pools remain composed
after an unqualified primary buffer until four distinct consecutive
qualified publications have been observed at real direct admission
attempts. Duplicate retries do not advance recovery; any unqualified
buffer resets it. The small per-output scalar state resets on source
lifetime or output epoch change. This heuristic reduces oscillation for
common double/triple buffer pools; it does not prove the complete pool,
change allocation flags, or introduce a timer or a new render wake.

### Same-cycle direct candidate reuse

Reuse only a positive presentation decision in the same runtime cycle,
with no intervening cursor service or interactive visual mutation.
Before admission, check render and scene generation, output size, active
source identity, exact surface lifetime/commit/content epoch and pending
publication debt. Otherwise perform the original full analysis. This is
not a persistent scene cache. The backend independently retains current
allocation, sync, output generation, mode, import, TEST_ONLY and
transaction ownership checks.

### Adaptive completion recovery and no-change accounting

A missing timestamp uncertainty bound does not prove an early physical
presentation. Retain the conservative receipt-based recovery and exact
transaction settlement, but only count a bounded earlier-than-lower-bound
observation against VRR when its anchor is itself in the recent bounded
physical history and the late-anchor exception does not apply. Keep the
existing strike threshold and generation scope. The receipt anchor may
be useful for conservative planning without qualifying as physical evidence.

An already represented direct primary can settle a no-visual-change batch
with the same qualified variable reservation selection as a real direct
submission. No ioctl, physical opportunity consumption or synthetic
presentation feedback is introduced; commit timing ownership still
requires a safe fixed reservation. Cursor-only completion under confirmed
AdaptiveSync advances at most one logical opportunity, and only with
bounded, forward timing consistent with a distinct refresh. Duplicate,
uncertain, too-short and asynchronous events settle ownership without
advancing the physical clock. Do not train fixed target-hit/miss metrics
from adaptive cursor completion. The cursor KMS service deadlines and
arbitration remain unchanged; this is accounting, not a new cursor
submission policy. Hardware testing of cursor motion and policy transitions
remains required.

### Qualified cadence publication

Publish the scheduler's VRR observation only after the corresponding
physical claim has been validated and committed. For a rejected variable
primary, the receipt-based recovery claim is still committed exactly
once, but its raw timestamp cannot enter the cadence or late-anchor
history. Reject a floored timestamp as cadence evidence as well. Cursor
completion supplies the same qualification verdict as the adaptive clock;
retire cursor service ownership even when there is no distinct refresh.
Keep raw timestamp uncertainty separate from physical qualification in
traces. Invalidate interrupted physical intervals and, for rejected primary
observations, reset the content cadence and desktop gate. Do not bridge an
unknown primary with an artificial long sample. The diagnostic floor
classifier respects the same qualification verdict. Composited recovery
commits the exact prepared physical claim, just as direct recovery does,
without rounding receipt delay into extra fixed-refresh opportunities.

### Predictive desktop cadence governor V2

The desktop-only Always policy learns from confirmed VSync primary content
while closed, and from consecutive qualified physical pageflip completions
(primary and cursor) while open. Game owners remain independent. Mode,
context and output generation changes invalidate training. The first
completion after a transition is an anchor, not an interval.
Known below-floor gaps are ambiguous (the driver may perform LFC), so
they do not train the oscillation estimator. No synthetic refresh or
division of DRM sequence counts is used to infer panel frequency.

Lag-2, lag-3 and lag-4 recurrence checks require phase consistency and a
predicted swing above the existing threshold. The twelve-interval reactive
check remains a fallback; coherent rate changes requalify instead of being
treated as recurring instability. Median/MAD and fast/slow integer EWMAs
provide diagnostic evidence and gate stable-time recovery. The score is
heuristic, not a calibrated probability. Reopening requires 16 contiguous
fixed primary intervals, with a new window after a coherent rate step.
Backoff escalates from 2 to 60 seconds; 30 seconds of qualified stable
observations (not wall-clock idle) restore the initial cooldown.
No additional KMS credit, timer, wakeup, or synthetic frame is introduced.

Trace fields: `desktop_cadence_context`, `vrr_predictive_governor`,
`vrr_predicted_interval_ns`, `vrr_gate_last_close_reason`,
`vrr_predictive_fallback_entries`, `vrr_gate_confidence_score`,
`vrr_gate_median_ns`, `vrr_gate_mad_ns`, `vrr_gate_fast_ewma_ns`,
`vrr_gate_slow_ewma_ns`, `vrr_gate_stable_evidence_ns`.
Set `OBLIVION_ONE_VRR_PREDICTIVE_GOVERNOR=off` to disable the periodic
predictor and adaptive-mode rate-step exception. The qualified observation
path and fixed-mode safety checks remain enabled. Physical flicker and LFC
behavior require hardware validation.

### Cadence Governor V2.1

Range-ambiguous intervals break periodic phase and stable-time recovery,
but a 16-event quality mask bounds the retained in-range observations.
Sparse fallback requires at least eight qualified samples, three large
deviations, and sufficient heuristic evidence. It never predicts across
an ambiguous gap. Pure below-floor evidence cannot request a fallback.
Three coherent rate transitions with at most one second between adjacent
transitions raise the recurrence score above the decision threshold; an
isolated rate step requalifies instead. Fixed-grid step detection tolerates
sub-period jitter without confusing alternating quantization with a plateau.
The lag-2/3/4 predictor shares one bounded history snapshot. A gate edge
requests primary reevaluation even if a cursor-only completion triggered
it; admission and commits remain the scheduler's responsibility.
The score is an evidence heuristic, not a probability. Hardware validation
is still required.

Additional trace fields: `vrr_gate_qualified_samples`,
`vrr_gate_quality_window`, `vrr_gate_rate_transitions`.


### Adaptive VRR Render Ahead (P4)

The speculative render path still requires one exact submitted composited
adaptive predecessor, one additional free slot, fresh near-ceiling owner
receipt cadence, four contiguous qualified primary intervals, and a healthy
worker. There is no new KMS credit or fixed-grid deadline. P4 uses the same
AdaptiveRenderJournal prediction used by Adaptive Triple Buffering: measured
p90 with bounded render-risk uplift; sustained end-to-end service pressure
adjusts the maximum lead between one-sixth and one-third of a refresh period.
KMS service is not added to speculative render work. Uncertainty margin is
bounded at 250 us and by the refresh period. Cold or insufficient render
history falls back to ordinary reactive VRR. No timer is armed to reach the
speculative window. The actual admission time rechecks owner receipt freshness.

Adaptive speculative intents carry the exact scene owner root and a
two-period lifetime, preserved across binding; owner changes or expired
intents are abandoned using the existing ownership-recovery path.
Ordinary reactive frames and existing submitted ownership are unaffected.
The existing near-ceiling qualification remains deliberately conservative;
P3 desktop flicker scores are not reused as a game timing estimator.

The legacy fixed-margin overlap planner remains selectable with
`OBLIVION_ONE_VRR_ADAPTIVE_RENDER_AHEAD=off`. The existing
`OBLIVION_ONE_VRR_RENDER_AHEAD=off` disables overlap entirely.
Trace action `adaptive_cost` reports preparation, margin, pressure cap and
sustained service estimates. Actual latency and GPU savings remain unmeasured.


### Adaptive VRR Render Ahead V2

The physical upper-bound estimate no longer includes the safety margin:
the margin extends the lead budget monotonically until the pressure cap,
rather than cancelling or narrowing admission. The explicit interval
[start, earliest) is re-evaluated at admission. An eligible too-early
predecessor may earn a single conditional wake on the existing event-loop
deadline; the full scene, owner receipt and pipeline are requalified at
that wake. No polling or additional KMS authority is introduced.
Focus and fullscreen-owner generation are checked in addition to the root
identity; app-rule changes invalidate that generation. The worker rejects
expired overlap reservations before each real ioctl, including retries.
The main thread restores exact ownership and terminalizes the expired frame.
Feedback adjusts lead margin using exact render-fence evidence, and
repeated speculative discards impose a bounded cooldown. This remains a
heuristic, and is not a new render-service estimator or a measured gain.


### Adaptive VRR Render Ahead V2.1

Preparation feedback measures the exact fence against the predecessor
pageflip (the bound successor window's anchor). Successor readiness is
reported separately. A signed 100 us deadband prevents premature margin
decay near the predecessor; absent exact fence evidence does not reduce
discard pressure. Discard history expires after one second. READY
abandonment records feedback after successful terminalization through
the common recovery helper, except reconfiguration (new output lifetime).
Worker rejection paths also account for speculative discards.

An armed predecessor-scoped wake remains due until the presentation
planner consumes it. A deadline that has become due before installation
is delivered by the existing absolute timerfd, not dropped. Policy
resets clear both the pending and consumed wake identity.

A shared atomic scene-owner epoch lets the KMS worker reject a changed
owner generation immediately before submission and on retries, through
the existing validation-invalidation recovery path. The epoch is
conservative and compositor-wide; focus changes on another output can
still invalidate speculation. This check does not revoke an ioctl that
already passed admission, or substitute for scene/output validation.
Full hardware qualification and per-output owner epoch isolation remain
pending.


### P5.0 / P5.1 — Output epochs and DRM capability discovery

Speculative owner tokens are now identified by (logical output ID, epoch).
Each KMS worker observes the token of its output. Focus and fullscreen
ownership changes invalidate known affected outputs using workspace
assignment and surface membership; ambiguous scopes, workspace transitions,
policy and topology changes remain conservative. Retiring an output also
invalidates its old token. The worker checks the logical output identity
as well as the epoch before ioctl admission. No change to KMS credit.

Passive VRR capability discovery records the connector advertisement and
the CRTC control independently; support requires both and ordinary VRR.
A CRTC exposing PASSIVE_VRR_DISABLED alone is not sufficient. Passive
signalling keeps the link in VRR mode during fixed-rate operation; it is
not an instantaneous refresh-rate selector. No new atomic property writes
are enabled. The current NVIDIA DP-1 (620.85.02, CachyOS 7.3.7-2) exposes
VRR_ENABLED and PASSIVE_VRR_DISABLED but not passive_vrr_capable. No
explicit target-Hz control was observed in the exposed properties.
The existing pageflip-driven policy is retained. Hardware and multi-output
validation remain pending.


### P5.2 — Capability-driven refresh control

The typed RefreshControlCapabilities/Request/Plan layer resolves fixed-rate
and variable presentation requests before atomic property programming. The
only supported variable mechanism today is pageflip-driven VRR. Exact
millihertz requests explicitly fail, rather than silently changing modes,
issuing dummy pageflips, or inventing KMS properties. Connector capability
must be exactly one, matching atomic request validation. Passive signalling
is discovered independently and is not an explicit refresh-rate mechanism.

Use `astreactl vrr capabilities connector=DP-1` for an opt-in diagnostic.
It reports the available mechanism, explicit-rate and passive-signalling
support, nominal active-mode frequency and configured minimum/range source.
These are not measurements of the instantaneous panel refresh. The existing
global, connector and application get/set responses retain their wire shape.
There are no new property writes, timers, modesets, or changes to the
cadence governor or Adaptive Triple Buffering.


### P5.3 — Live refresh qualification and cadence governor

The planner and pageflip recorder consume the same typed variable-refresh
availability (connector unsupported, CRTC control missing, physical
generation rejected, or available). The configured policy and confirmed
KMS presentation mode remain separate. A capability/qualification edge
or new output generation invalidates cadence evidence, secondary holds,
speculative wake and overlap feedback. Same-generation transitions retain
the desktop flicker cooldown; changes to passive signalling support alone
do not invalidate the pageflip timing mechanism. Training after a changed
qualification requires an exact transaction created after the change.
Both direct and composited primary settlements refresh generation rejection
before training or binding new speculative work. Existing physical settlement
is not replaced by a prediction. Trace fields expose method, availability
and passive capability; no new DRM property writes or timing pulses.


### P5.4 — Hysteretic floor-transition governor

A fixed-size, per-output state machine separately classifies qualified,
consecutive AdaptiveSync primary completion gaps as in-range, boundary,
or below-floor relative to the known nominal VRR floor. It uses a 5%
period deadband (at least 200 us), three consecutive samples to establish
a side, four established crossings in a rolling one-second window, and
a 250 ms freshness limit. It ignores the first three intervals after
a broken chain. Unknown range, uncertain/invalid timestamps, cursor-only
completions, mode/qualification changes and long gaps reset the chain.
Stable below-floor cadence and near-boundary jitter do not prove
instability. Raw DRM sequence counts remain advisory, not LFC proof.

Repeated confirmed crossings can close the existing predictive desktop
gate under the On policy; the existing cooldown and requalification
remain authoritative. Cadence owners (including games) retain reactive
VRR: during a fresh crossing guard, secondary-only holds and speculative
overlap admission/binding are disabled. Cursor piggyback remains
unchanged to avoid gratuitous cursor-only flips. The feature follows
the existing predictive-governor opt-out. No panel frequency is inferred,
no synthetic refresh is generated, and no service deadline is derived
from the EDID minimum. Trace fields expose band, stable side, crossing
count, active guard and desktop fallbacks. Physical LFC remains the
driver/panel's responsibility; hardware flicker improvement is unmeasured.


### P5.5 — Synchronization audit

Cadence learning is scoped to the effective policy, exact root and
output-local owner epoch. A change invalidates floor learning, desktop
prediction, secondary hold, overlap feedback and pending speculative
wake without deleting physical KMS settlement evidence. Transactions
created before the new scope cannot qualify learning. Planner and
pageflip paths agree on the root independently of published content
sequence. Auto pageflips reuse the cached policy on an unchanged epoch;
On and changed epochs re-evaluate the scene. Structural visibility
changes conservatively invalidate owner tokens. Session lock transitions
invalidate before changing phase. A qualified cursor-only completion
breaks the floor sample chain but cannot immediately cancel a proven
250 ms guard; it cannot extend that guard either.

No additional KMS credit, property write, timer or synthetic refresh is
introduced. An epoch check cannot revoke an already admitted ioctl.
The audit is software-only; physical VRR/LFC, multi-output behavior and
flicker remain unqualified until hardware validation.


### H1 / H2 — Semantic epochs and windowed output filtering

Changed XDG/X11 app identity and latched presentation metadata invalidate
affected output-owner tokens before publishing the new metadata. Popup
visibility changes and interaction admission invalidate the affected
scope (unknown membership remains conservative). Windowed VRR now
filters focused and topmost owners, popup blockers and owner content
sequence by the presenting logical output's cached render targets.
Single-output behavior is retained. Fullscreen composition/occlusion
and global interaction/workspace safety guards remain unchanged.
No physical multi-head qualification or already-admitted ioctl revocation
is implied.


### H3 — Owner-qualified speculative feedback

The overlap context retains its exact owner epoch, physical output
generation and original admission timestamp through deferred binding.
Feedback requires the live owner token and the current recorder domain to
match, with admission at or after the most recent owner and capability
qualification boundaries. Late completions after an ownership or output
change settle normally but cannot alter the new owner's margin or
discard cooldown. The preparation expiry is not a feedback deadline:
a submitted frame may physically complete after it. Legacy context-free
overlap remains feedback-free. No new KMS operations or credits.


### H4 — Directional rate-transition classification

Coherent plateau changes are now classified by the direction of their
mean interval change. Consecutive changes in the same direction coalesce
into one run; the recurrence fallback requires three alternating runs
(two reversals) within a single rolling one-second window. Old runs expire
independently, rather than extending evidence indefinitely through a
chain of pairwise-close transitions. A bounded three-timestamp history
requires no allocation. Breaks in qualification reset the history.
The periodic predictors, sparse/reactive deviation fallback, floor
guard, fixed-grid reopening and backoff retain their existing rules.
The existing rate-transitions trace now counts directional runs; separate
fields report reversals and the latest direction. Tests cover monotonic
rising/falling plateaus with jitter, actual alternating plateaus,
window expiry, invalid timestamps and a swing superimposed on a trend.
No change to KMS credit or physical timing; flicker improvement requires
hardware validation.


### H5 — EDID declaration and collection validation

Only complete CTA extensions within the base block's declared extension
count may contribute FreeSync ranges. The complete data-block collection
is checked before accepting a range, including malformed suffixes and
contradictory AMD range blocks in the same extension. Valid base range
limits remain a weaker fallback for incomplete/corrupt extensions.
Extra extension-count override formats are not interpreted by this
minimal parser. No new physical timing or LFC claim is introduced.
