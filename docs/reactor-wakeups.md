# Reactor wakeups — initial audit (2026-11-30)

Baseline on running pre-DRM-review release, 10.002 s live session:
763.7 cycles/s, CPU 12.80% of one logical core, Wayland readiness
270.44/s, timers 91.58/s, DRM/KMS/render worker 77.98/s each,
render fence 77.88/s, explicit sync 58.39/s, continuation 2/s.
The sources overlap. This is not an idle-only controlled benchmark.
Raw data /tmp/typhon-reactor-baseline-10s.json.

Confirmed dependency mismatch: cargo tree selects server_system via
libwayland_1_23 and the running binary links libwayland-server.so.0.
wayland-backend 0.3.15 system dispatch_client delegates to
dispatch_all_clients, which returns wl_event_loop_dispatch's status
rather than a request count. The old rotation ran 32 global dispatches
per pass, and incorrectly classified their successful zero return as
empty. Replace with one display.dispatch_clients call and count actual
backend dispatch invocations; retain legacy request/client counters as
unavailable (zero). The pre-existing acceptance bound remains; the
system backend never provided the assumed per-client request bound.
A nested epoll socketpair experiment did not reproduce stale readiness
after direct socket drain; no workaround is added for that hypothesis.

Wake reason instrumentation now covers wallpaper and discovery, visits
only set bits, and preserves the 24-entry legacy arrays with separate
two-entry fields. The pending DRM patch is preserved at
/tmp/typhon-drm-parked-before-reactor.patch. Development target is Aether.
Native A/B performance and subsequent eventfd/timer audit remain open.


## KMS completion notification coalescing

Use the existing completion queue mutex to serialize publication,
notification and normal reactor consumption. A nonempty queue already
owns its wake; only empty-to-nonempty transitions write eventfd.
The consumer clears the fd and drains the queue while holding the same
mutex. Fatal notification remains unconditional because a preceding
notification may have failed. Non-semaphore eventfd reads remain
nonblocking; no intentional delay or batching window. Joined teardown
keeps its existing lossless settlement/error handling. Expose successful
writes and coalesced publications separately.


## Timer identity

The existing planner already chooses the earliest deadline across all
owners and heads, and caches an unchanged timerfd deadline. Repeated
Instant-to-monotonic conversions previously sampled separate clock
references each cycle, introducing timestamp jitter even for an unchanged
Instant. On Linux both clocks use CLOCK_MONOTONIC; a single bracketed
reference pair gives stable identities (including past deadlines).
Do not add slack or suppress a genuine overdue deadline. Track actual
timerfd_settime attempts and unchanged skips in performance snapshots,
and distinguish unchanged wake plans from arm/disarm transitions in
wake authority diagnostics. Zero absolute deadlines are normalized to 1
so they cannot silently disarm the timer.


## Worker-to-reactor fence notification

Fixed-primary KMS submit acknowledgements can already observe the
render timing fence before registering it. Use the same nonblocking
timing sample and deadline-miss accounting as the normal fence wake.
When evidence is available, retain it on the pending frame, consume
the timing fd and skip epoll registration. Otherwise register as before;
level-triggered readiness covers a signal racing the registration.
Skip the optimization when suspended, shutting down, reconfiguring or
another fence already owns the reactor registration. Variable-primary
timing remains pageflip-owned. Submission and explicit-sync fences
are not removed. Count successful inline observations separately.


## Polling and retry deadlines

Direct-scanout deferral now owns an absolute retry deadline set at the
actual deferral, not at every wake-plan construction. Retain the existing
one-refresh fallback because timing rejection is not always covered by
external readiness. Actual new attempts can create new deadlines;
unrelated wake-plan reconstruction cannot postpone one. Explicit-sync
fallback retry advancement is constant-time even after long stalls;
skip clock sampling and retry work when no fallback watch exists.
No polling interval is lengthened and no acquire readiness is skipped.


## Review

The stage-5 match guard used an unstable if-let pattern guard. Replace
it with an ordinary tuple match. The explicit-sync fallback existence
check uses the map's O(1) emptiness test instead of scanning deadlines
before scanning due requests. Review confirms the production KMS
completion consumer holds the queue lock across fd drain and queue
consumption; separate drains are confined to joined teardown and tests.
The inline fence observation incurs one extra nonblocking poll when
the timing fence is not signaled; its net benefit requires native
qualification, particularly GPU-heavy workloads. No submission fence
or pageflip ownership is changed. The prior pageflip_tests filter
selected only one test; rerun the actual cycle::pageflip::tests module.
No release or commit yet. Keep the parked DRM patch untouched.


## Combined qualification (2026-12-01)

See gl-overhead.md for the full current-tree qualification, historical
comparison and raw log locations. Event loop 42/42, explicit sync
19/19, snapshots 12/12, Wayland dispatch 2/2, atomic KMS 122/122,
KMS worker 176/176, wake plan 38/38, pageflip 58/58, direct deferral
3/3, resource efficiency 4/4, fence timing evidence 1/1. Current
hardware smoke run: 3 x 600 client frames, no KMS rejection.
No commit, no restart; dedicated latency and controlled A/B remain
open. The preexisting RGBA16F diagnostic failure is recorded in the
combined qualification, with exact reproduction on a pre-GL binary.
