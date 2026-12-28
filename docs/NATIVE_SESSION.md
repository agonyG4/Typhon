# Native TTY/SDDM Session

Typhon is supported as a native TTY/SDDM Wayland compositor. The supported
session entry points are:

```bash
./bin/start-oblivion-one-tty -- kitty
./bin/install-start-oblivion-one --sddm-session
```

The installer writes an SDDM Wayland-session entry that runs the release
binary and may enable `OBLIVION_ONE_PERF_LOG=1` for diagnostics. The TTY
launcher defaults to a release build, the `oblivion-one-tty` socket, and
`OBLIVION_ONE_MODE=1920x1080@165`.

On NVIDIA, also run `./bin/install-start-oblivion-one --nvidia-profile`. It
installs `/etc/nvidia/nvidia-application-profiles-rc.d/50-oblivion-one.json`,
which applies the driver's own `No VidMem Reuse` profile
(`GLVidHeapReuseRatio = 0`) to `oblivion-one` and `astrea-shell`. The driver
ships that rule for Hyprland, KWin, mutter and wlroots but cannot match
Typhon, so without it freed GL buffers stay pooled and VRAM climbs for the
whole session. The profile is read at process start; restart the session
after installing it.

## Startup requirements

Native bootstrap needs:

- a valid `XDG_RUNTIME_DIR`;
- a usable libseat/logind/seatd seat or direct native permissions;
- a readable DRM card with a connected connector and usable CRTC;
- native EGL/GBM or an available CPU framebuffer fallback;
- keyboard and pointer input through libinput or an allowed raw fallback.

`oblivion-one doctor` reports these prerequisites. Missing seat, DRM, KMS,
renderer, or input resources cause startup to fail with the failed native
phase and the underlying error.

`WAYLAND_DISPLAY`, `WAYLAND_SOCKET`, and `DISPLAY` are ignored for runtime
selection. The native launchers unset them before starting Typhon. Children
launched after the Wayland socket is created receive the Typhon socket through
the compositor launch environment.

## Native settings

- `OBLIVION_ONE_MODE=auto|preferred|highres|highrr|WIDTHxHEIGHT[@HZ]`
- `OBLIVION_ONE_CURSOR_THEME=<theme>` and `OBLIVION_ONE_CURSOR_SIZE=<pixels>`
- `OBLIVION_ONE_NATIVE_APP_GPU=auto|gpu|cpu`
- `OBLIVION_ONE_SHELL_COMMAND='...'`
- `OBLIVION_ONE_PERF_LOG=1`

The explicit headless agent workspace is not a native fallback. For its separate runtime see [Agent runtime](AGENT_RUNTIME.md). Experimental secondary heads require TYPHON_SECONDARY_HEADS=1 at bootstrap; this enables an additional output path, not qualified general multi-monitor or hotplug support.

### Presentation and runtime policy defaults

These are the native parser values and runtime fallbacks. `auto` policies remain
bounded by discovered capabilities and transaction validation.

| Policy | Accepted values | Default | Effective fallback and status |
| --- | --- | --- | --- |
| `OBLIVION_ONE_KMS_MODE` | `auto`, `atomic`, `legacy` | `auto` | `auto` selects Atomic first and falls back to Legacy only for Atomic capability, discovery, or initial `TEST_ONLY` failures. Later Atomic failures remain fatal. Explicit `atomic` failures are fatal. |
| `OBLIVION_ONE_OUTPUT_MODE_MUTATION` | `auto`, `off`, `qualification` | `auto` | Auto follows project-level output-mode production qualification; off always disables mode mutation; qualification explicitly crosses only that static gate and still requires every dynamic runtime safety check. |
| `OBLIVION_ONE_SCANOUT_BACKEND` | `auto`; Atomic aliases `gpu`, `native`, `native-gpu`, `native-egl-gbm`, `egl-gbm`, `gles-gbm`, `egl-gles-gbm`; rollback `native-egl-gbm-opaque`; CPU GBM aliases `gbm-cpu-write`, `gbm-cpu-write-pageflip`, `cpu-gbm-write`, `cpu-gbm-pageflip`, `cpu`, `cpu-gbm`, `gbm`, `egl`, `pageflip`, `gbm-egl`, `gbm-egl-pageflip`; dumb aliases `dumb`, `framebuffer`, `legacy` | `auto` | Auto chooses explicit Atomic EGL/GBM, then CPU GBM, then dumb when those capabilities are available. Explicit backend choices do not walk that fallback list. Unknown values warn and use `auto`. The opaque path is rollback-only and is never selected automatically. |
| `OBLIVION_ONE_KMS_COMMIT_WORKER` | `off`, `auto`, `force` | `auto` | Auto uses the worker on Atomic KMS; worker startup failure warns and continues synchronously. Legacy KMS remains synchronous. `force` fails on Legacy KMS or Atomic worker startup failure; `off` is intentionally synchronous. Invalid explicit values are configuration errors. |
| `OBLIVION_ONE_TRIPLE_BUFFERING` | `auto`, `off`, `force` | `auto` | Auto selects triple buffering only with proven capabilities and useful overlap; otherwise it stays double-buffered. `force` does not bypass capability blockers and falls back to double buffering with a doctor warning. Invalid values are configuration errors. |
| `OBLIVION_ONE_DIRECT_SCANOUT` | `auto`, `off`; deprecated alias `experimental-auto` | `auto` | Direct Scanout is project-qualified for production automatic use. Auto attempts eligible candidates on the explicit Atomic EGL/GBM path when the effective KMS worker is healthy and the session permits output. Each candidate still needs exact scene, device, format/modifier, plane, generation, synchronization, cursor, presentation-state, and KMS validation. A candidate that cannot be proven falls back to composition. Unknown values, including `force`, warn and resolve to `off`. |
| `OBLIVION_ONE_VRR` | `off`, `auto`, `on`; aliases `0`/`false`/`no`/`disable`/`disabled` and `1`/`true`/`yes`/`enable`/`enabled` | `auto` | Phase 1 is implemented. Auto requests Adaptive Sync only for eligible solitary-fullscreen candidates; Atomic connector/CRTC capability and exact request validation still govern. Unknown values warn and resolve to `auto`. When unset, the policy saved by `display.vrr.set` (`astreactl vrr off|auto|on`, stored in `$XDG_CONFIG_HOME/AstreaOS/typhon/display-vrr.json`) is used; `display.vrr.set` also switches the live session on the next frame. The global policy is a fallback for connectors without an override; per-connector overrides take precedence, including over this environment fallback. See [Presentation Modes v1](wayland/PRESENTATION_MODES_V1.md#phase-1-qualification-boundary). |
| `OBLIVION_ONE_TEARING` | `off`, `auto` | `auto` | Auto may request async page-flip only when its surface hint, fullscreen, cursor/plane, sync, timing, format, and exact KMS checks allow it, so ordinary windowed use is unaffected. An unset variable resolves to `auto`; any other unrecognized value resolves to `off`. |
| `OBLIVION_ONE_CURSOR` | `auto`, `hardware` (`hw`, `drm`), `software` (`sw`, `cpu`) | `auto` | Auto uses an available safe hardware cursor and falls back to software. Explicit `hardware` fails startup if its requested hardware path cannot be established. Unknown values warn and use `auto`. |
| `OBLIVION_ONE_CURSOR_SCHEDULING` | `auto`, `piggyback`, `software` | `auto` | Auto uses normal cursor/output arbitration; `piggyback` prioritizes primary work, and `software` selects software cursor scheduling. Unknown values warn and use `auto`. |
| `OBLIVION_ONE_DMABUF_KMS_PREFERRED` | `auto`, `off`, `force` | `auto` | Auto prefers exact same-FOURCC renderer/KMS modifier intersections only on NVIDIA EGL. Force removes incompatible advertised choices only when a safe replacement exists; it cannot create a missing intersection. Unknown values warn and use `off`. |
| `TYPHON_EGL_CONTEXT_PRIORITY` | `auto`, `high`, `medium` | `auto` | Auto requests HIGH when `EGL_IMG_context_priority` is advertised. High explicitly requests HIGH but falls back to default context creation if the request is rejected or the extension is unavailable. Medium preserves the previous default-priority behavior and is the rollback/A-B control. Unknown values warn and use `auto`. |
| `OBLIVION_ONE_SCHEDULING_QOS` | `off`, `auto`, `require` | `auto` | Off makes no scheduler changes. Auto tries verified `SCHED_RR` priority 1 with `SCHED_RESET_ON_FORK` and a finite soft RT-time guard, then RTKit/direct high-priority FAIR, then normal scheduling. Require fails startup unless the reactor's RR state verifies. RTKit realtime is excluded while child resource-limit isolation remains unresolved. Invalid values are configuration errors. |
| `OBLIVION_ONE_RENDER_WORKER` | `off`, `auto`, `force` | `auto` | Controls the Atomic EGL/GBM render worker. Invalid values are configuration errors. |
| `OBLIVION_ONE_VRR_RENDER_AHEAD` | `off`, `on` | `on` | Permits guarded VRR preparation ahead of an exact submitted predecessor, with stable near-ceiling cadence, cost qualification and an available third slot. Does not grant extra KMS credit. Explicit off or an unrecognized value disables overlap. |
| `OBLIVION_ONE_DMEM_FOREGROUND` | `auto`, `on`, `off` | `auto` | Unknown values warn and use `auto`. |
| `TYPHON_XWAYLAND` | `off`, `base`, `lazy`, `eager`, `satellite` | `satellite` | Satellite starts on the first local display connection; `lazy` and `eager` select the native managed XWM. Unknown values warn and resolve to `off`. See [the modern XWayland profile](xwayland-modern-profile.md). |

`OBLIVION_ONE_OUTPUT_MODE_MUTATION` is read once from the compositor launch
environment during native bootstrap and is not persisted or changeable through
Settings or a control command. Its default is `auto`; the current
`OUTPUT_MODE_SELECTION_RUNTIME_QUALIFIED` project constant remains `false`, so
normal sessions keep advertising `modeSelectionSupported=false`.
`qualification` is reserved for explicit target-hardware qualification and is
not an end-user feature. It does
not bypass Atomic KMS, exact mode inventory, supported live scanout,
generation/transaction validation, persistence, compensation, or rollback
checks. `off` is the emergency disable even after future project-level
qualification. Only the literal values `auto`,
`off`, and `qualification` are accepted; invalid explicit values are
configuration errors.

EGL context priority is a scheduling hint; a successful HIGH request may still be
assigned MEDIUM or another priority by the driver. Native renderer startup emits
one `typhon egl: event=context_priority` line with the selected policy, extension
status, attempted fallback details, and assigned priority when the driver exposes
it. A failure to inspect this optional extension or query the assigned priority
does not by itself prevent renderer startup. This policy does not guarantee a
performance improvement; compare native workloads before drawing conclusions.

`experimental-auto` is accepted temporarily for existing launch scripts and emits
a deprecation warning; `auto` is the canonical Direct Scanout policy. The
project-level hardware qualification is complete, but it does not qualify an
individual buffer. Each candidate remains untrusted until semantic analysis
and the exact `DirectPlaneValidationKey` validation path accepts it, including
required `TEST_ONLY` and real-submit conditions. There is no global sticky
candidate-qualified flag. Runtime state, exact blockers, validation-cache
counters, and `TEST_ONLY`/submission/presentation counters describe current
behavior.

The current Direct Scanout attempt requires effective KMS worker transport and
a present worker handle. With worker `off`, Legacy KMS, or `auto` startup
degraded to synchronous KMS, ordinary composition continues and Direct Scanout
remains configured but is not attempted. This is a current path limitation,
not a fatal session condition; the KMS worker doctor entry reports worker
startup degradation.

With Atomic KMS, `OBLIVION_ONE_CURSOR=auto` selects the discovered universal
cursor plane when its ARGB8888 storage can be allocated safely. This applies to
the explicit EGL/GBM, opaque EGL/GBM compatibility, CPU GBM, and asynchronous
dumb-framebuffer scanout paths. `hardware` fails startup if that plane or its
linear cursor buffer cannot be established; `auto` uses a visible software
cursor instead. Atomic cursor state participates in every primary `TEST_ONLY`
and commit, including compatibility scanouts, while cursor-only pageflips
preserve Direct Scanout and do not complete compositor frame batches. A
client-provided cursor that cannot be reproduced exactly in the Atomic cursor
buffer blocks Direct Scanout and is composed.

All nonblocking Atomic commits share one CRTC ownership slot and watchdog,
including Atomic commits submitted by compatibility scanouts. Cursor-only
timeouts follow the same final-drain and recovery path as primary timeouts. A
hidden pointer disables the cursor plane without blocking Direct Scanout; a
visible software or unsupported client cursor forces composition. Legacy cursor
ioctls are used only when the effective KMS backend is Legacy.

Typhon loads the compositor-owned `left_ptr` once at native startup. Theme and
size overrides use `OBLIVION_ONE_CURSOR_THEME`/`OBLIVION_ONE_CURSOR_SIZE`, then
`XCURSOR_THEME`/`XCURSOR_SIZE`, with the XCursor default theme and size 24 as
fallback. `XCURSOR_PATH` and standard XDG icon paths, including
`index.theme` inheritance, are resolved by the pinned pure-Rust `xcursor`
dependency. Its immutable ARGB8888 image and hotspot are shared by software
composition, EGL, Atomic, and Legacy cursor uploads without `libXcursor` FFI.

The compositor CLI retains only native configuration: `--check`, `--socket`,
and an optional application after `--`. Former host-window and demo commands
are invalid.

## Runtime sequence

```text
Wayland server bind
  → native bootstrap
  → seat/session acquisition
  → DRM device open
  → KMS target and mode selection
  → scanout/renderer initialization
  → input, shell capability handoff, and shell startup
  → NativeRuntime event cycle
```

The event cycle owns seat lifecycle, DRM pageflips, Wayland dispatch, input,
frame scheduling, presentation feedback, child supervision, recovery, and
shutdown. Optional application utility failures are non-fatal; failures in
native bootstrap and required runtime components are returned.

## Validation

Run before a hardware session:

```bash
bash -n bin/start-oblivion-one bin/start-oblivion-one-tty
OBLIVION_ONE_DRY_RUN=1 ./bin/start-oblivion-one-tty
cargo test native_input_backend_plan --bin oblivion-one
cargo test native_wakeup_uses --bin oblivion-one
```

Real TTY/KMS validation is still required across the supported drivers. SDDM
integration is intentionally documented as experimental rather than complete.


### Per-output Adaptive Sync

The display page and scoped control commands select a DRM connector name.
The saved override follows that connector, not the physical monitor if it
moves to a different port. A connector without an override inherits the
legacy global setting (environment, persisted global policy, or Auto).

```sh
astreactl vrr get connector=DP-1
astreactl vrr set off connector=HDMI-A-1
astreactl vrr set auto connector=DP-1
astreactl vrr set inherit connector=HDMI-A-1
```

Overrides are written atomically to
`$XDG_CONFIG_HOME/AstreaOS/typhon/display-vrr-outputs.json`. The scoped
snapshot distinguishes configured policy, inheritance, support and the
last pageflip-confirmed active state. A policy change does not override
hardware qualification. The existing secondary-head enablement and
hotplug limitations are unchanged; multi-output hardware qualification
is still required.


### Application Adaptive Sync rules

Automatic uses the existing fullscreen owner or a focused topmost managed
window advertising Wayland game content. An exact application override can
nominate a window even when its client has no content-type hint. Use the
compositor's app ID (XWayland derives it from WM_CLASS), as shown by
`astreactl windows`. Rules are case-sensitive and stored privately in
`$XDG_CONFIG_HOME/AstreaOS/typhon/display-vrr-apps.json`.

```sh
astreactl vrr get app=org.vinegarhq.Sober
astreactl vrr set on app=org.vinegarhq.Sober
astreactl vrr set off app=discord
astreactl vrr set inherit app=discord
```

Display Off is a hard veto; app Off vetoes a focused app on the corresponding
output or the fullscreen owner. App On permits windowed VRR only while the
owner is eligible; Auto/inherit follows detection. Windowed ownership does not
change fullscreen occlusion or tearing eligibility. Lock, workspace overview,
workspace transitions, popups, interaction and competing foreground windows
conservatively suspend windowed ownership. The display Always setting still
allows the existing desktop cadence governor when there is no game owner.
Hardware/driver qualification and physical pacing remain to be verified.
