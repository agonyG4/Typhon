# Scheduling QoS Phase 1 and the Phase 2 Render Boundary

Phase 1 keeps the native runtime's current rendering ownership. The
`OBLIVION_ONE_SCHEDULING_QOS=auto` policy protects the native reactor with
verified `SCHED_RR` priority 1 and `SCHED_RESET_ON_FORK` when direct setup and a
finite soft `RLIMIT_RTTIME` guard are available. It falls back to RTKit
high-priority FAIR, direct negative nice, and ordinary `SCHED_OTHER` in that
order. RTKit realtime grants are intentionally excluded while Typhon's child
limit restoration is not proven for that path. KMS remains a `SCHED_OTHER`
worker and may receive high-priority FAIR scheduling. The parser default is
`auto` (`src/native/scheduling_qos.rs`); `off` disables all scheduler changes and
`require` fails startup unless the reactor's `SCHED_RR` state verifies.

QoS setup runs at lifecycle boundaries. The reactor does not call D-Bus from
its cycle. Audited helper creation temporarily changes an RT creator to
`SCHED_OTHER` before creating a pthread, then restores the creator's verified
prior state. The new thread raises its own inherited nice value to Typhon's
startup value in its trampoline before role registration or generic work. That
preserves an RTKit FAIR grant on the reactor without letting helper work
inherit it. The KMS thread applies its FAIR policy from its own startup.
Managed child launches restore Typhon's startup nice value and original
`RLIMIT_RTTIME` in the post-fork, pre-exec path and clear ambient capabilities.
Normal demotion retains `SCHED_RESET_ON_FORK` when it is already set, so an
RR reactor becomes `SCHED_OTHER | SCHED_RESET_ON_FORK`; ordinary workers that
do not have the flag stay on bare `SCHED_OTHER`. Effective scheduling class
and reset-on-fork state are reported independently.

The QoS subsystem reserves process-level `SIGXCPU` once it installs its
fail-safe handler. Typhon leaves that disposition installed for the process
lifetime; with no active reactor the handler returns without action. No other
Typhon subsystem uses `RLIMIT_CPU`, installs a `SIGXCPU` action, or owns this
signal. The handler only demotes the known reactor TID with
`SCHED_OTHER | SCHED_RESET_ON_FORK`, records atomic evidence, and returns after
successful demotion. If that legal preserving syscall fails, it exits the
process rather than leave a possibly runaway RT reactor active.

Session suspend and shutdown demote the reactor before controlled KMS joins.
Session recovery tries direct scheduling only, so the runtime thread never
waits for RTKit over D-Bus. A diagnostic KMS TEST_ONLY geometry probe now
returns a receiver polled by later cycles; it no longer waits synchronously for
KMS completion.

The QoS doctor snapshot refresh uses a nonblocking registry read. Promotion and
session reacquisition take the registry lock while the reactor is still
ordinary, then publish the verified state before entering realtime. If a worker
holds the registry during a doctor request, the response samples the reactor's
kernel state directly and returns a registry-busy reason; worker rows are
omitted for that response instead of waiting on the worker.

## Realtime KMS and render workers

`OBLIVION_ONE_RT_WORKERS` defaults to `all`; `kms` and `off` are rollbacks. `kms` raises the KMS
commit worker to verified `SCHED_RR` priority 1 with `SCHED_RESET_ON_FORK`, and
`all` also raises the render worker. It applies only when
`OBLIVION_ONE_SCHEDULING_QOS` is `auto` or `require`; with QoS `off` no worker
is changed. Under load, FAIR workers can wait for CPU for a large fraction of
each second while the RR reactor waits almost not at all, which is why the
workers can be promoted. Measured under 24 stress-ng CPU workers on 12 cores,
`kms` cut the KMS worker's run-queue wait from about 61 ms/s to 0.5 ms/s at p95.
Under the same load the FAIR render worker still waited about 225 ms/s at p95,
so `all` is the default, matching KWin, whose renderer runs on its realtime
main thread. A reactor RT-budget overrun retires the budget and demotes every
worker with it; a render-worker overrun is logged and demotes only that worker.

Workers use the reactor's RT budget and SIGXCPU fail-safe. The reactor arms
the budget first and applies worker RR only after its own RR state verifies.
Each worker has its own bounded watchdog slot (16 per role, excess workers
remain FAIR), and the SIGXCPU handler demotes
the overrunning worker itself to `SCHED_OTHER | SCHED_RESET_ON_FORK`. The
cycle boundary then logs the overrun and sets the worker to nice -10.

A worker never remains RR while the budget is inactive. Budget retirement,
session suspend, and shutdown each demote RR workers to high-priority FAIR
before the process-wide `RLIMIT_RTTIME` is restored. Workers that overrun are
not automatically re-promoted for the reactor or KMS roles. Render is the
exception: the reactor admits it to RR at a verified idle frame boundary,
including workers registered after startup. This never takes an RT grant from
a worker-side thread or bypasses an inactive reactor budget.

### Scoped render RT and recovery

The render command lane stays high-priority FAIR for lifecycle commands,
capture, shader reload, scratch maintenance and frame batches that publish
GPU resources or finish outstanding GPU work. Ordinary frame admission can
restore RR when the reactor is still RR and the 100 ms guard is armed. A
per-worker nonblocking admission gate serializes promotion against autonomous
scratch maintenance; the reactor never waits for maintenance. On contention,
maintenance waits on the command channel instead of polling. Healthy RR
admission and completion bypass recovery locks; an atomic ready flag gates
retries, and a pending-incident bitset keeps healthy reactor cycles cheap.

A render overrun records the frame ID and operation phase before immediate
signal-path demotion. The cycle observes confirmed FAIR state, restores the
guarded process-wide limit and starts a 1, 2, then 4 second cooldown. A retry
also requires eight successfully rendered frames with at most 20 ms thread
CPU and 50 ms wall time each. Only the reactor can re-promote the registered
worker at the next eligible frame admission. A fourth overrun without sustained
recovery, failed budget rearm, or failed RR request leaves render FAIR for the
rest of the process. After at least 60 seconds and 120 healthy RT frames,
the strike history resets. The watchdog keeps active TIDs registered until
verified kernel demotion, including suspend, shutdown and worker retirement.
Failure to re-arm the process-wide guard disables RR for every role. Smaller
valid inherited budgets remain respected. KMS and
reactor overruns retain their existing conservative behavior.

KMS diagnostic geometry probes and TEST_ONLY validation execute in a scoped
FAIR region. The next actual commit restores RR only while worker admission
is open and the verified reactor budget is active. The scope never holds its
lifetime lock across driver calls; shutdown and session suspension close
promotion admission before retiring registered targets. Normal KMS commits
bypass scheduler syscalls when already RR. TEST_ONLY is sometimes on the
presentation critical path; the latency tradeoff requires driver benchmarks.

Atomic EGL domains now avoid redundant eglMakeCurrent calls by checking the
actual thread-local EGL context/display binding, not a shadow cache. All
these bindings are surfaceless; candidate swaps and teardown still switch
contexts when required. Render overrun telemetry identifies context
activation, target preparation, scene drawing, screencopy, fence export,
control batches and exceptional finish work. Recovery consumes the existing
frame-completion timestamp instead of querying another clock. Per-worker
telemetry occupies separate cache lines, and phase transitions do not
rewrite the frame ID. CPU-only control bookkeeping bypasses context
activation entirely; resource invalidation keeps the conservative binding.

These thresholds are initial policy constants, not hardware-qualified values.
Stress tests on supported drivers must measure actual recovery, missed frames,
and the rate of overruns before tuning them.

## Phase 2 render-worker boundary

The next refactor should split the current `AtomicEglGbmScanout` ownership
across these source boundaries:

- `src/native_output/runtime/presentation_cycle.rs::render_present_and_update_metrics`
  currently executes from the native runtime cycle.
- `src/native_output/scanout/atomic_egl_gbm.rs::AtomicEglGbmScanout::render_to_slot`
  owns `egl.make_current`, scene draw requests, GL scene drawing, and render
  fence creation.
- `src/egl_renderer.rs::GlesSceneRenderer::draw_scene_to_target` owns the GL
  scene-render entry point and renderer resources.
- Presentation planning, output ownership, frame/transaction identity, and
  Wayland state remain with the native reactor.
- EGL/GL contexts, `GlesSceneRenderer`, and render-only GPU resources move to
  one render worker. Timed DRM/KMS submission stays with the existing KMS
  worker.

The render queue must have one executing job and at most one replaceable
pending job. Pending work may be superseded before GPU ownership begins. Once
rendering starts, each frame or transaction must settle its terminal ownership
exactly once. The KMS worker queue, wake deadlines, EBUSY handling, TEST_ONLY
flow, generation checks, and completion ownership remain unchanged.

Phase 1 does not make the reactor a strictly bounded real-time thread: acquire,
prepare, presentation planning, and EGL/GL driver work still execute in the
runtime thread. While RR is active, those GL/driver calls therefore also run
under RR; the desired FAIR render boundary is not established until Phase 2.
Wayland admission rotates over bounded batches of accepts and clients, but the
pinned `wayland-backend` API drains all pending requests for one selected
client inside a dispatch call. Request-count service is therefore not strictly
bounded per client; the RT budget is the fail-safe for a pathological
continuously flooding client until a budgeted backend dispatch API is
available. Hardware qualification must determine whether this Phase 1
ownership split is adequate for the target workload.
