# Wayland dispatch qualification

The 30 November 2026 checkout was compared with the release running on the
165 Hz native session. The candidate used the same default Cargo features and
contained the work in progress for the reactor, KMS and GL renderer.

In the native baseline, dispatch attempts divided by dispatch passes was
exactly 32 for the desktop, two 900-frame Wayland FIFO `vkcube` runs and
Wayland `mpv`. The compositor used 13.5% of one core on the desktop,
19.9–20.6% with `vkcube`, and 18.1% with `mpv` in this capture. These
scene measurements describe the running baseline and depend on desktop load.

## Isolated comparison

Both releases ran in headless mode with no shell. A single driver process held
32 Wayland connections open and cycled through them, sending a `wl_display.sync`
and checking the callback and `delete_id` before sending the next request.
Each run warmed up with 128 syncs and measured for two seconds. Three runs per
binary were interleaved A/B/B/A/A/B. CPU was measured from the compositor's
user and system ticks in `/proc`.

| Median | Running release | Candidate |
|---|---:|---:|
| Compositor CPU per sync | 11.69 µs | 6.75 µs |
| Syncs per second | 66,268 | 99,923 |

This workload isolates protocol traffic. CPU per sync fell about 42%. The
desktop CPU, frame latency and cadence of the candidate still need a native
DRM comparison. The candidate also completed `vkcube` and `mpv` in a headless
session using the NVIDIA render node.

## Regression results

- 185 focused library tests passed. The full library suite had 4,706 passes,
  18 failures and 10 ignored tests. Two failures passed on serial rerun. Of
  the remaining failures, 15 reproduced with the 27 November test binary.
  The scaled left-edge resize anchor failure also reproduced in an earlier
  binary from 30 November and its cause remains unverified.
- 337 of 338 selected binary tests passed. The RGBA16F terminal blur exactness
  check also failed with the 27 November binary.

Native baseline and headless measurements are in `diagnostics/perf/` under the
local Aether Cargo target, as `baseline-wayland.json` and
`headless-wayland-dispatch-ab.log`.
