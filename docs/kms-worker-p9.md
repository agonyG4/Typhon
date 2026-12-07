# KMS worker P2-P9 qualification boundary

The worker retains one kernel-owned atomic commit and at most one queued
successor. Exact bundle identities, output generations and CRTC IDs determine
dependency readiness. A queued successor cannot satisfy its own prerequisite.
Cursor fusion remains restricted to the pre-freeze mailbox, with the same
presentation reservation, validation base and revision ordering. The arbiter,
swapchain and transaction ledger still own the physical submission capacity.
General multipane reordering or an overlay-only queue is not enabled by this
series; those would require a shared admission/ownership redesign.

## Adaptive hold policy

The production default remains immediate. On a rebuilt running session,
select the experimental mode with:

    astreactl presentation set held=adaptive

Restore the baseline with:

    astreactl presentation set held=immediate

Adaptive holds only an eligible fixed-refresh composited primary, by at most
250 microseconds relative to the earliest legal submission, with twice the
learned dispatch budget reserved. Cold history, outstanding tail guard or
recent EBUSY suppresses optional holding. EBUSY extends a 250 ms per-class
cooldown. Cursor-only scheduling and direct scanout retain their usual
behavior. This is measured-dispatch-aware, not a proven vendor-specific
physical-latch predictor. It does not guarantee that an optional hold improves
latency.

## Hardware comparison

Use fresh separate logs and the same GPU, driver, monitor mode, refresh rate,
power state, workload, VRR/tearing policy and instrumentation settings for
Typhon immediate, Typhon adaptive and KWin. Test idle, cursor-only, animated
desktop, fullscreen composition, direct scanout, GPU saturation, modesets,
hotplug and session recovery. Repeat trials in randomized order; separate cold
and warm observations. Report frame delivery and deadline misses, median and
p95/p99 latency, CPU consumption, atomic ioctls, EBUSY, dropped frames and
pageflip timeouts. Measure cursor-to-photon latency externally for a physical
claim; an ioctl return is not a physical presentation timestamp.

For each Typhon run, capture the final quiescent worker metrics and run:

    bin/qualify-kms-worker path/to/session.log

A missing counter, no traffic, unresolved ownership or a safety failure
must not pass qualification. Do not treat a successful unit-test run or this
log checker as evidence that Typhon outperforms KWin. The latter needs
comparable live measurements.

No live session switch, install or hardware qualification was performed in
this series. The installed KWin package was 6.8.4-1.1 at the time of review.
