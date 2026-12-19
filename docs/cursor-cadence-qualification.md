# Cursor cadence qualification (P5–P7)

The presentation trace now records `cursor_epoch_submitted` for accepted
worker cursor payloads. It identifies the logical transaction and the physical
carrier separately. The planned epoch is immutable; the submitted epoch and
motion revision are the actual accepted values, including late latching.
`hardware_visible` excludes hidden cursor payloads from motion cadence.
A submission alone is not a presentation: join the carrier to a pageflip.
The older sampled responsiveness join remains a planned-epoch join; it is
not evidence of the actual late-latched position.

Use `bin/analyze-cursor-cadence.py TRACE --refresh-hz 165` on a trace exported
by `astreactl presentation trace start PATH` and `astreactl presentation trace stop`.
Use `--cursor-trace PATH` to summarize input dispatch, hit testing and scene
resolution in a sampled responsiveness export, and `--motion PATH` for an
optional same-capture CLOCK_MONOTONIC evdev JSON array of [ns, dx, dy].
Do not compare source-clock timestamps without verifying clock compatibility.
The analyzer separates trace source/process/output domains, breaks continuity
at retention loss, hidden states and unknown completions, and refuses to
infer actual motion cadence from legacy traces. Each output also carries a
`warnings` list that says why a report cannot support a conclusion: the cursor
was hidden for every submission (a focused game or pointer lock), it was
visible but never moved, or fewer than 1,000 motion observations exist. Repeated motion revisions do
not count as new position updates. The dense-input heuristic requires temporal coverage as well as event density
for nominal 1 kHz input (no uncovered interval above 4 ms). Catch-up bursts
after input producer stalls are excluded. This is not proof of continuous
physical motion. No metric is optical input-to-photon latency.

## Qualification matrix

Record release binary SHA, exact display mode, GPU/driver, input device/rate,
actual VRR state and presentation mode, and workload for each trial.
Keep all other settings fixed and compare the same binary with
`TYPHON_CURSOR_GUARD_HYSTERESIS=0` and `=1`, in alternating order.

| Case | Required observation |
| --- | --- |
| Idle desktop | Visible hardware cursor, fixed refresh |
| Dynamic composited desktop | Same reproducible scene load, fixed refresh |
| Fullscreen Direct Scanout | Actual direct scanout, visible hardware cursor, fixed refresh |
| Confirmed VRR | Actual VRR active, stable in-range application rate |
| VRR low-rate/LFC | Record actual cadence and mode; do not assume a fixed refresh grid |
| Cursor hide/reveal and output transition | Exclude hidden/reconfigured intervals from comparisons |

Use at least three matched trials per condition, with enough actual motion
presentations for stable percentiles (at least 1,000 for P99). Compare valid
sample counts, motion presentation gaps, dispatch and apply miss deltas,
queue and ioctl timing, and primary presentation deadlines. Inspect rejected
or unjoined records instead of silently counting them as successes. Use the
two-refresh gap statistic only as a fixed-refresh diagnostic; under VRR use
the measured presentation intervals and physical target evidence instead.
Input sample analysis should distinguish dispatch, hit testing, scene
resolution and arbitration rather than assigning a tail to the largest
lifetime counter. Compare trace-off/on workload and primary cadence to
assess measurement overhead.

Do not automatically restart a running desktop. Install a known release
build and start the controlled test session explicitly. Keep hysteresis
disabled by default unless repeated hardware results demonstrate a benefit
without primary pacing or cursor freshness regressions. Unit tests and
synthetic traces qualify invariants, not real hardware improvements.
