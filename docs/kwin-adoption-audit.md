# KWin adoption audit

> Historical comparative audit of the November snapshot; feature gaps, defaults and suggested actions are not a current capability inventory. See [current documentation](README.md).

Study of what Typhon can take from KWin: algorithms, protocols, subsystems and
product features. Every entry names the KWin source to read and the Typhon
code it would touch.

- KWin: `invent.kde.org/plasma/kwin` master `c90230b` (2026-11-14), the
  Plasma 6.9 development branch. Plasma 6.8 shipped on 2026-10-14.
- Typhon: `main` at `63981393`.
- Hardware context: single NVIDIA 3060 Ti (nvidia-open), one CRS24B DP panel,
  FreeSync 48-165 Hz, sole user.

Paths below are relative to each repository root.

## How to read this

Each item has:

- **What KWin does**: the mechanism, with the file to read.
- **Typhon today**: what exists, verified in the tree.
- **Value / cost**: value for *this* user and setup, plus a rough effort.
- **Action**: the concrete next step.

Tiers:

- **S**: tied to a problem the user hit or measured.
- **A**: clear win, moderate cost.
- **B**: useful, but not urgent.
- **No**: Typhon is already ahead, or the item does not apply.

## Summary

| # | Item | Tier | Effort |
|---|------|------|--------|
| 1 | XRandr emulation for fullscreen X11 games | S | S-M |
| 2 | VRR for X11/Proton fullscreen games (PES 2021 report) | S | investigate |
| 3 | GPU-idle wake heuristic (DVFS clock ramp) | S | S |
| 4 | Asymmetric adaptive commit safety margin | S | S-M |
| 5 | Compositor restart without losing clients (socket wrapper) | S | M |
| 6 | Client ping, unresponsive detection, frozen-app dimming, kill prompt | A | S-M |
| 7 | Output configuration store keyed by display setup | A | M |
| 8 | Commit failure recovery and pageflip-timeout diagnosis | A | S |
| 9 | Gamepad input counts as user activity | A | S |
| 10 | Cheap missing protocols (batch) | A | S each |
| 11 | `xdg_foreign_v2`, `xdg_toplevel_drag_v1`, `ext_idle_notify_v1` | A | S-M |
| 12 | Overview (Mission Control) plus touchpad gestures | A | L (Eclipse + compositor) |
| 13 | Retire xwayland-satellite for Typhon's managed XWM | A | M-L |
| 14 | Color pipeline: ICC per output, 3D LUT, colorop abstraction | B | L |
| 15 | Night Light as a compositor color transform (True Tone fallback path) | B | M |
| 16 | Window rules breadth (41 properties) | B | M |
| 17 | Placement policies (smart / under mouse / centered / dialog) | B | S-M |
| 18 | Accessibility: sticky/slow/bounce keys, zoom | B | M |
| 19 | `text-input-v3` + input method (IME, emoji) | B | M |
| 20 | Session restore (`xdg_session_management_v1`) | B | M |
| 21 | ftrace markers for Perfetto/gpuvis | B | S |
| — | Blur, desktop VRR gate, direct scanout on NVIDIA, overlays on NVIDIA, multi-GPU, DRM lease, Vulkan | No | — |

## Tier S

### 1. XRandr emulation for fullscreen X11 games

**What KWin does.** Older X11 games (PES 2021 under Proton) change the screen
mode when they enter fullscreen. Xwayland never touches the real mode.
Instead it writes `_XWAYLAND_RANDR_EMU_MONITOR_RECTS` (x, y, emulated w, h per
output) on the client's windows. The WM must then configure the fullscreen
window to the *emulated* size, and Xwayland scales it to the output through
`wp_viewport`. See `src/x11window.cpp`, `X11Window::configure` (around line
3460), and `XrandrEventFilter` in `src/xwayland/xwayland.cpp`.

**Typhon today.** No hit for `RANDR_EMU` anywhere in `src/`. The managed XWM
has a RandR model (`src/xwayland/xwm/randr.rs`) but no emulation support. In
satellite mode the behavior depends on satellite.

**Value.** A game running at a non-native resolution gets a window of the
wrong size: black borders, the wrong scale, or extra configure round-trips.
It does not explain judder on its own, but it is the class of difference
between "plays fine on KDE" and "feels off on Typhon".

**Action.**

1. Read `_XWAYLAND_RANDR_EMU_MONITOR_RECTS` when a managed X11 window is
   fullscreen.
2. Configure the window to the emulated size for the output it sits on.
3. Add a test with a fake property, and a live check with a game that sets a
   lower resolution.

### 2. VRR for X11/Proton fullscreen games

**User report (2026-11-14).** With VRR on, PES 2021 feels much smoother under
KDE 6.8 than under Typhon.

**Hypothesis.** PES caps at 60 fps and the panel runs at 165 Hz. With VRR
the panel follows at 16.7 ms. Without it, frames alternate between 2 and 3
vblanks (12.1 / 18.2 ms), the same judder pattern as the phase-4 baseline.
Typhon in `auto` needs a solitary fullscreen tree. Under satellite, earlier
notes recorded `atomic_capable=false` on that path, and
`exact_kms_qualification_rejected` has already silently pinned a whole session
to vsync once.

**What KWin does.**

- **Per-frame VRR decision.** VRR is on when the active window covers the
  output, is fullscreen (the `Automatic` default, via a window rule), and the
  output is capable. See `src/compositor.cpp`, around line 880.
- **Graceful fallback.** If a commit fails, KWin drops one level at a time:
  `AdaptiveAsync`, then `AdaptiveSync`, then `VSync`, and retries on the next
  frame. There is no sticky rejection. See `DrmOutput::present`,
  `src/backends/drm/drm_output.cpp:300-350`.

**Action.**

1. Measure before patching. On KDE, capture a MangoHud frametime log. On
   Typhon, capture
   `OBLIVION_ONE_PERF_LOG=1 OBLIVION_ONE_PERF_LOG_EVENTS=native.vrr,native.output_presentation`.
   Compare the intervals (16.7 vs 12.1/18.2) and read `vrr_blocker`.
2. If VRR is blocked, check whether the X11 fullscreen window counts as a
   solitary fullscreen tree under both satellite and the managed XWM.
3. Consider KWin's per-frame fallback in place of sticky qualification
   rejections.

### 3. GPU-idle wake heuristic

**What KWin does.** In `RenderLoopPrivate::scheduleRepaint`
(`src/core/renderloop.cpp`), if more than 100 vblanks have passed since the
last presentation, the GPU is assumed to be in a low clock state. The
expected compositing time is raised to a full vblank interval, so the first
frame after idle starts early instead of missing.

**Typhon today.** Measured: p99 is bound by clock-ramp misses, and DVFS
render spikes are the documented limit (buffering-matrix notes). The first
frames after idle are exactly where those spikes land.

**Value / cost.** This targets the known tail problem. It is about 10 lines
in the wake planner (`src/native_output/runtime/wake_plan.rs` /
`src/native/presentation_deadline.rs`).

**Action.**

1. Add "idle longer than N refreshes → budget a full refresh for the first
   frame".
2. A/B it with the existing latency probe and the trace harness, focusing on
   the late count after idle periods.

### 4. Asymmetric adaptive commit safety margin

**What KWin does.**

- **Margin rule.** The commit thread compares when each commit actually
  returned against `target pageflip − base margin`. If late, the miss is added
  to the margin right away. If early, the margin shrinks by 10% of the surplus.
  The extra margin is clamped to `[0, min(3 ms, vblank/2)]`, and the base is
  vblank time + 1 ms. See `DrmCommitThread::submit` in
  `src/backends/drm/drm_commit_thread.cpp`.
- **Render-time prediction.** `RenderJournal` (`src/core/renderjournal.cpp`)
  tracks an exponential mean (500 ms time constant) plus a decaying variance
  (6 s), and predicts mean + 2×variance, with a 2 ms floor.
- **Latest-ready selection.** The thread sleeps until `target − margin`,
  merges or drops superseded commits, and submits the newest one whose buffers
  are ready (`optimizeCommits`, `isReadyFor`).

**Typhon today.** Late-latch v1 (`d62530b2`) and the learned margin v2
(`998b91e0`) were A/B'd. They gave 0.4-1 ms better p50 but 1-3 more late frames
per 10 s, so the default stayed `immediate` (`91d9b554`). KWin ships this
model as its default.

**Action.**

1. Implement KWin's exact asymmetric rule (instant grow, 10% decay, 3 ms cap)
   as a third variant behind `start=late`, and rerun the same matrix.
2. Separate desktop from game workloads. A steady game load is where a learned
   margin should win, and it was not measured before.

### 5. Compositor restart without losing clients

**What KWin does.** `kwin_wayland_wrapper` (`src/helpers/wayland_wrapper/`):

- creates and locks the Wayland socket, then passes the fd to `kwin_wayland`;
- restarts KWin on any non-zero exit, with a crash counter capped at 10 and
  exit code 133 as a clean restart request;
- keeps the socket alive across restarts, so Qt 6 apps reconnect
  (`QT_WAYLAND_RECONNECT=1`) instead of dying.

**Typhon today.** The launcher runs `oblivion-one` directly. A compositor
restart kills every client, including the Claude session (noted in the VRR
memory: "restarting the compositor kills Claude's own session"). Only
`astrea-sessiond` has reconnect logic, and it is for system actions.

**Value.** This changes the edit-build-test loop. Typhon could be restarted
to test a change without losing the session. Eclipse is Qt 6, so the shell
would survive too.

**Action.**

1. Write a small socket-holder wrapper (Rust) in `bin/` that passes
   `WAYLAND_SOCKET` / the listen fd and respawns on failure.
2. Export `QT_WAYLAND_RECONNECT=1` in the session environment.
3. Check which non-Qt clients survive (GTK does not reconnect; kitty does
   not). Xwayland must also be restartable.

## Tier A

### 6. Client ping and unresponsive handling

**What KWin does.**

- Pings via `xdg_wm_base` (`pingTimeout` in `src/xdgshellwindow.cpp`, around
  line 316).
- Dims windows that do not answer (the `frozenapp` effect, "Reduce saturation
  of unresponsive apps").
- Offers a kill prompt (`src/killprompt.cpp`, `src/helpers/killer`).

**Typhon today.** `Pong` is accepted and ignored
(`src/compositor/protocols/xdg.rs:172`). Typhon never sends a ping, so there
is no frozen-app signal for the UI or for the dock.

**Action.**

1. Ping on focus and on close request.
2. Expose "unresponsive" through `astrea_toplevel_management_v1`, so Eclipse
   can show a macOS-style "Force Quit" and the compositor can desaturate the
   window.

### 7. Output configuration store

**What KWin does.** `src/outputconfigurationstore.cpp` (1830 lines):

- Stores one config per *set of connected displays*.
- Matches each output by EDID identifier, then EDID hash, then MST path, then
  connector name, using each level only when it is unique.
- Handles partial setups and lid-closed configs.
- Picks a mode with preference rules.
- Picks a scale from physical DPI: target 96 dpi for desktops, clamped to
  1-3×, rounded.

**Typhon today.** `persisted_output_configuration` exists in
`src/native_output/runtime/output_configuration.rs`. Multi-output is opt-in
(`TYPHON_SECONDARY_HEADS=1`) and not usable day to day.

**Action.** Before the multi-output push, copy the identity-matching ladder
and per-setup storage model. It is the part that makes hotplug "just restore
what I had", and it is pure logic that is easy to test.

### 8. Commit failure recovery and pageflip-timeout diagnosis

**What KWin does.**

- **Commit failure.** If an atomic commit fails while several commits are
  queued, KWin merges them into one, re-tests it, and retries before dropping
  frames (`DrmCommitThread::submit`).
- **Pageflip timeout.** When a pageflip never arrives, it logs a
  driver-specific bug-report line (NVIDIA forum, i915 issue tracker) with the
  commands to collect evidence.

**Typhon today.** Has a 1 s page-flip watchdog (`src/native/scheduler.rs`,
`DEFAULT_PAGE_FLIP_WATCHDOG_NS`).

**Action.** Compare what Typhon does on watchdog expiry and commit failure.
Adopt merge-and-retry where Typhon would currently drop or stall.

### 9. Gamepad input counts as user activity

**What KWin does.** The `src/plugins/gamecontroller` plugin opens evdev game
controllers directly (they are not udev-restricted) and resets idle timers on
input, so the screen does not blank mid-match. It can also emulate input
devices.

**Typhon today.** No gamepad handling.

**Value.** The user plays PES with a controller. This is cheap and avoids
DPMS or lock during play when the game does not inhibit idle.

### 10. Cheap missing protocols

KWin implements these (most are advertised in the live KDE session) and
Typhon does not (checked against Typhon's `GlobalDispatch` impls).
`ext_foreign_toplevel_list_v1` is the exception: KWin does not ship it, but it
is the standard read-only counterpart. Each is small.

| Protocol | Why it matters |
|----------|----------------|
| `wp_single_pixel_buffer_manager_v1` | GTK4, mpv and Firefox use it for solid backgrounds and video letterboxing. Lets video plus black bars go to direct scanout instead of composition |
| `wp_alpha_modifier_v1` | Video players and browsers fade surfaces without re-rendering |
| `wp_fixes` | `wl_registry` destroy. Trivial |
| `xdg_wm_dialog_v1` | Modal dialog hint: dim or attach the parent, macOS sheet behavior |
| `xdg_system_bell_v1` | Visual bell. Eclipse could flash the bar |
| `xdg_toplevel_tag_v1` | Stable per-window tags for window rules |
| `ext_foreign_toplevel_list_v1` | Standard read-only toplevel list (Typhon has the wlr one) |
| `xx_pip_v1` | Picture-in-picture windows (Firefox) with correct placement |
| `wp_security_context_v1` | Flatpak marks sandboxed clients. Complements `astrea_shell_auth_v1` |
| `wp_color_representation_v1` | YUV/range metadata for video buffers. Needed later for YUV overlay scanout |

### 11. Medium-value protocols

- **`zxdg_exporter_v2` / `zxdg_importer_v2` (xdg-foreign).** xdg-desktop-portal
  uses it to parent file choosers and dialogs to the requesting app. Without
  it, portal dialogs float unattached.
- **`xdg_toplevel_drag_v1`.** Chromium/Brave and Firefox tab drag-out
  (dragging a tab into a new window).
- **`ext_idle_notifier_v1`.** Standard idle notifications for idle daemons and
  the lock flow.

### 12. Overview (Mission Control) and gestures

**What KWin does.** The `overview` and `windowview` effects (QML), and
touchpad gestures (`src/gestures.cpp`) for workspace switching and overview.
It also has screen edges and hot corners (`src/screenedge.cpp`).

**Typhon today.** No overview, no gesture handling, no hot corners.

**Value.** This is the most macOS-defining feature Astrea does not have yet.
It should live in Eclipse, fed by window thumbnails (screen capture) and a
compositor "layout mode", not inside the compositor. KWin's QML overview is a
design reference.

### 13. Retire xwayland-satellite

**Context.** KWin runs Xwayland directly, rootless, with its own X11 WM, and
games work. Typhon already has a managed XWM of about 37k lines
(`src/xwayland/xwm/`, the default `ManagedLazy` mode). The user runs satellite
instead for maximize/minimize and for compatibility.

**Action.**

1. List what satellite does that the managed XWM does not (maximize/minimize
   via `_NET_WM_STATE`, Steam CSD).
2. Close those gaps, starting with item 1.
3. Make managed mode the daily driver again. This removes the proxy hop in
   the gaming path and the fork maintenance.

## Tier B

### 14. Color pipeline

**What KWin does.**

- `src/core/colorpipeline.cpp`, `colorspace.cpp`, `iccprofile.cpp` and
  `colorlut3d.cpp` build a color pipeline per output.
- `src/backends/drm/drm_colorop.cpp` maps it onto hardware colorops: 3x4
  matrices, 1D LUTs, a tetrahedral 3D LUT, and per-plane pipelines.
- Covers ICC profiles per output, HDR (PQ/HLG), EDR headroom, and brightness
  animation.

**Typhon today.** `src/compositor/color.rs` (286 lines) advertises sRGB and
gamma 2.2 only and rejects ICC ("not supported yet").

**NVIDIA note.** KWin does **not** treat the CRTC `CTM` as post-blend on
NVIDIA (`src/backends/drm/drm_crtc.cpp:64-67`). True Tone works on this
machine (validated 1:1), but a shader-side color transform is the portable
fallback.

**Value.** Low for an SDR panel. Revisit with an HDR monitor or if
calibration (ICC) becomes a goal.

### 15. Night Light as a color transform

**What KWin does.** `src/plugins/nightlight` computes a temperature schedule
and applies it through the color pipeline. It is exposed over D-Bus
(`org.kde.KWin.NightLight`).

**Value.** It gives True Tone a second backend: a final-pass shader matrix
when the CTM is unavailable or misbehaves, and a model for the D-Bus surface.

### 16. Window rules

**What KWin does.** `src/rules.h` has 41 rule properties (`check*`), and
rules can match by class, title, role and type. Adaptive sync and tearing are
themselves rules.

**Typhon today.** Partial (7 files mention window rules). Worth widening for
per-app VRR/tearing, blur and opacity overrides.

### 17. Placement policies

**What KWin does.** `src/placement.cpp`: smart (minimal overlap), centered,
under mouse, zero-cornered, random, maximizing, dialog-on-parent, utility,
OSD, and picture-in-picture.

**Action.** Compare with Typhon's current policy. At least dialog-on-parent
and smart placement are worth matching.

### 18. Accessibility

**What KWin does.** Plugins `stickykeys`, `slowkeys`, `bouncekeys`,
`mousekeys`, `zoom`/`magnifier`, `colorblindnesscorrection`, `invert`, plus
the a11y D-Bus that lets screen readers ask which window is under the
pointer.

**Value.** Low for this user now.

### 19. Text input and input method

`text-input-v3` + `input-method-v1` (`src/inputmethod.cpp`). This enables
IME, Fcitx/IBus and emoji pickers. Typhon has none. Medium value if an emoji
picker or compose UI is wanted in Eclipse.

### 20. Session restore

`xdg_session_management_v1` (`src/wayland/xdgsession_v1.cpp`), shipped in
Plasma 6.7. Apps restore their window geometry and state after relogin.

### 21. ftrace markers

`src/ftrace.cpp` writes begin/end markers to `trace_marker`, so a compositor
frame lines up with kernel/GPU events in Perfetto or gpuvis. Typhon's trace
harness is richer for its own events but cannot correlate with driver
activity. Since `perf` is blocked here, ftrace via tracefs might be the
cheaper way to see NVIDIA DVFS against frames.

## Not worth taking

| Area | Why |
|------|-----|
| Blur | KWin uses Dual Kawase with a cached unblurred background. Typhon has retained outputs, damage-aware reuse, grouping, materials, and auto blur on opaque windows. Typhon is ahead |
| Desktop VRR | KWin's `Automatic` mode only covers fullscreen. Typhon's `DesktopCadenceGate` (`src/native_output/runtime/vrr_cadence.rs`) is what KWin plans (kwin#194). Typhon is ahead, and it could be upstreamed |
| Direct scanout / overlays on NVIDIA | KWin keeps overlay planes **off** on NVIDIA and AMD (on only for Intel since 6.7). Typhon's primary-plane direct scanout works on this GPU |
| Multi-GPU swapchain, DRM lease, virtual outputs | Single GPU, no VR headset |
| Lid switch, tablet mode, auto-rotate, sensor proxy | Desktop machine |
| Vulkan renderer | KWin's `src/vulkan/` is still building blocks (buffer, device, queue, texture, render-time query). Nothing to take yet |
| Built-in PipeWire screencast | Typhon plus XDPH already reaches 84 fps with no duplicates. Revisit only for per-window capture features |

## Where KWin confirms Typhon's designs

KWin reached the same designs independently, with much less code. Useful as
a sanity check and as a simplification target:

| Typhon | KWin equivalent |
|--------|-----------------|
| Cadence owner plus secondary frame hold (VRR phase 4) | `RenderLoop::repaintDriver()`: the active window with frame time ≤ 33 ms drives VRR. Other repaints wait up to 33 ms (`delayedVrrTimer`) |
| Cursor retarget under VRR (phase 3) | Async cursor plane updates with `allowedVrrDelay` = 1 / (min VRR Hz + 2) (`compositor.cpp:727`) |
| Sustained triple buffering (credit-2) | Double/triple switch with 10-frame hysteresis, using predicted render time vs 0.95 × vblank |
| Apply guard floor | `RenderJournal` 2 ms floor |

Size comparison: KWin's render loop is 381 lines and its commit thread is 416.
Typhon's pacing, dispatch and pageflip files exceed 16k lines. Typhon carries
more qualification and diagnostics. If an area is rewritten, KWin's version
is the minimal reference.

## Suggested order

1. **Item 2 (measure PES)**, then **item 1 (RandR emulation)** and
   **item 13 (managed XWM gaps)**. This answers the KDE-vs-Typhon gaming
   question with data.
2. **Item 5 (restart wrapper).** It speeds up every later iteration.
3. **Items 3 and 4 (idle heuristic, adaptive margin)** as one A/B session
   with the trace harness.
4. **Item 10 (cheap protocols)** in one batch, and **item 6 (ping and
   unresponsive)**.
5. **Item 7 (output store)**, as the first step of the multi-output work.
6. **Item 12 (overview)** as the next Eclipse feature.
