# Typhon

Typhon (the `oblivion-one` binary) is a native TTY/SDDM Wayland compositor
written in Rust. It is the graphical foundation of AstreaOS. It owns the
Wayland server and starts through the native seat, DRM/KMS, renderer, input,
and shell runtime. It has no host-window execution path for the native desktop. An explicit headless agent workspace is available separately. See the [documentation index](docs/README.md).

## Supported launch model

Use a TTY or the installed SDDM Wayland session:

```bash
./bin/start-oblivion-one-tty
./bin/install-start-oblivion-one --sddm-session
```

The general launcher is also native-only:

```bash
./bin/start-oblivion-one -- kitty --class TyphonTerminal
```

Launching from inside another graphical session does not select a different
runtime. Typhon either acquires the native seat and DRM output or exits with a
native startup diagnostic. `WAYLAND_DISPLAY`, `WAYLAND_SOCKET`, and `DISPLAY`
are not product-mode selectors. The launch scripts remove them before starting
Typhon; clients launched by Typhon receive Typhon's own Wayland socket.

Native startup requires a usable `XDG_RUNTIME_DIR`, a seat manager or direct
native permissions, a DRM device with a connected connector, and usable input
and rendering support. `oblivion-one doctor` reports the detected prerequisites.

## Agent workspaces

Typhon provides a separate headless workspace through the explicit headless and agent commands, and application-granted access to windows in the native desktop through astreactl computer. These are distinct paths; session separation is not a security sandbox. See [Agent runtime](docs/AGENT_RUNTIME.md).

## Workspace overview

Press **Ctrl+Up** to see live window previews and workspace cards on the focused
monitor. Click a window to focus it, click a card to switch workspaces, or drag
a window onto a card to move it there. **Ctrl+Down** shows windows of the
focused application. Press **Esc** to dismiss either view.

## Hot corners

Hot corners start disabled. Configure each corner in
`${XDG_CONFIG_HOME:-$HOME/.config}/AstreaOS/typhon/hot-corners.json`:

```json
{
  "top_left": "workspace_overview",
  "top_right": "app_expose",
  "bottom_left": "show_desktop",
  "bottom_right": {
    "application": {
      "app_id": "org.gnome.Calculator",
      "command": ["gtk-launch", "org.gnome.Calculator"]
    }
  }
}
```

Omit a corner or set it to `null` to disable it. Use the window's application ID
from `astreactl windows` for `app_id`. Typhon brings its existing window forward
or runs the command if it cannot activate one. The command array contains the
executable followed by its arguments.

Use permissions `700` on the `AstreaOS` and `typhon` configuration directories
and `600` on the JSON file. Typhon reads the file when the native session starts.
Hold the pointer in an outer corner for 250 ms, then move out of the corner to
rearm it. Corners shared with another monitor are skipped.

## Night Shift

Night Shift warms the display with the CRTC color matrix, layered on top of any
True Tone white point. It runs as a user service (`resources/systemd/astrea-nightshift.service`,
enable it with `systemctl --user enable --now $PWD/resources/systemd/astrea-nightshift.service`);
Settings also starts it when you turn Night Shift on, and a lock keeps it to one instance. It watches
`${XDG_CONFIG_HOME:-$HOME/.config}/AstreaOS/typhon/night-shift.json`, so edits
apply immediately:

```json
{
  "enabled": true,
  "schedule": "sunset_sunrise",
  "latitude": -23.55,
  "longitude": -46.63,
  "kelvin": 5500,
  "transition_minutes": 30
}
```

`schedule` is `sunset_sunrise` (needs `latitude` and `longitude`), `custom`
(`"from": "22:00"`, `"to": "07:00"`) or `always`. `kelvin` is the warmest
temperature (1900-6500). The display fades in after the start and out after the
end over `transition_minutes`. The daemon does not poll: it sleeps until the
next start, end or fade step (a fade updates every 20 s), a config edit, or a
compositor restart, and it turns Night Shift off when it exits.

Drive it by hand with `astreactl nightshift get|off|set kelvin=K`; the daemon
overrides manual values at its next change.

## Idle power

`astrea-powerd` turns the display off, suspends and shuts down the computer
after the idle times chosen in Eclipse Settings, stored in
`${XDG_CONFIG_HOME:-$HOME/.config}/AstreaOS/typhon/power.json`:

```json
{"display_off_minutes": 10, "suspend_minutes": 30, "shutdown_minutes": 0}
```

Zero means never, the default for all three. The compositor starts the daemon
with the session only when a time is set or game mode is on, and it exits once
there is nothing left to do. Idle time
comes from `ext_idle_notifier_v1`, so idle inhibitors (video players) hold every
stage, as do logind block locks, a game registered with GameMode and requests
to `org.freedesktop.ScreenSaver`; playing sound and requests to
`org.freedesktop.PowerManagement.Inhibit` hold suspend and shutdown. Using a
game controller counts as activity and turns the display back on.
Shutting down is announced one minute ahead and any activity cancels it.

The panel is switched with `astreactl display-power get|on|off`
(`display.power.get` / `display.power.set {"on": bool}` on the control socket).
Turning it off needs the Atomic backend with a single active output, and waits
until composition owns the screen and nothing is in flight. Only input, an
explicit `on` or a lock about to be shown turn it back on; control traffic and
connector events do not, since monitors drop their link in standby.

### Game mode

The same daemon sets the computer up while a game is played, unless the file has
`"game_mode": false`. A game is one registered with GameMode, or a fullscreen
window that is a Steam or Windows game, Gamescope, or an application whose
desktop entry has the `Game` category. Meanwhile it

- holds the `performance` profile of power-profiles-daemon, which goes back to
  the user's own afterwards (choosing another profile by hand wins);
- silences notifications with `org.freedesktop.Notifications.Inhibit`; critical
  ones still show and the rest wait in the history;
- keeps `$XDG_RUNTIME_DIR/astrea-game-mode` locked (an open file description
  lock), which others check with `F_OFD_GETLK`: Eclipse's file indexer and
  wallpaper rotation pause, its semantic search stays off the GPU, and the
  compositor pauses animated wallpapers (`gamemode` in their preferences);
- limits the video memory of the other applications (`dmem.max` of their
  scopes) to what they hold plus 512 MiB, so that they do not take what the game
  needs. NVIDIA ignores the priority that `dmem.low` asks for but honours
  limits; OpenGL applications go on in system memory past it. When the card is
  nearly full, those that hold 256 MiB or more are also made to give it back:
  the limit drops to half of their use for three seconds and their windows are
  roused, since the driver only moves textures out when the application draws.
  Nothing is limited when the scope of the game is not certain.

The first three end with the daemon, even if it crashes; the limits are recorded
in `$XDG_RUNTIME_DIR/astrea-video-memory-limits` and lifted when it starts again.

Separately, entries of the `Game` category launched from the shell get
`WINEDEBUG=-all` and `VKD3D_DEBUG=none` unless the session sets them: a game may
otherwise write thousands of lines per second to the session log. Steam is left
alone, since Proton has its own defaults and `PROTON_LOG`.

## What runs by default

With no environment overrides, Typhon starts with these policies. Each `auto`
policy is bounded by discovered capabilities and exact validation, and falls
back to a safer path when a capability or check is missing.

| Area | Default | What it means |
| --- | --- | --- |
| KMS | `auto` | Atomic KMS first; Legacy only if Atomic is unavailable at startup. |
| Scanout backend | `auto` | Explicit Atomic EGL/GBM, then CPU GBM, then dumb framebuffer. |
| KMS commit worker | `auto` | Atomic commits are submitted from a dedicated worker thread (bounded queue of one job). Startup failure degrades to synchronous submission with a warning. |
| Render worker | `auto` | Rendering can run on its own worker for the Atomic EGL/GBM path. |
| Buffering | `auto` | Starts double-buffered. Moves to triple buffering only when the deadline predictor or a proven readiness miss asks for it and every capability check passes. |
| Direct scanout | `auto` | Eligible candidates are validated with `TEST_ONLY` on the primary plane. A rejected candidate returns to composition. Needs the Atomic EGL/GBM path with a healthy KMS worker. |
| VRR | `auto` | Requests Adaptive Sync only for eligible solitary-fullscreen candidates. |
| Tearing | `auto` | Async page-flip is requested only for eligible fullscreen clients that ask for tearing and clear every async blocker. `off` disables it. |
| Cursor | `auto` | Hardware cursor when it can be established safely, software otherwise. |
| XWayland | `satellite` | On-demand xwayland-satellite; `lazy` and `eager` opt into the native managed XWM. `off` and `base` are also accepted. |
| Scheduling QoS | `auto` | Tries `SCHED_RR` for the reactor, then high-priority FAIR, then normal scheduling. `off` makes no scheduler changes. |

The effects engine ships canonical blur semantics and terminal Kawase fusion
enabled. Checkpoint dependency pruning, precomputed window blur, and the
regional demand planner are newer and stay off by default.

## Native configuration

Current native controls are environment-based. The native session guide is the
source of truth for accepted values, defaults, maturity, and fallback behavior
for presentation and runtime policies: [Native session configuration](docs/NATIVE_SESSION.md#presentation-and-runtime-policy-defaults).

Common controls:

- `OBLIVION_ONE_MODE` selects the display mode (`auto`, `preferred`, `highres`, `highrr`, or `WIDTHxHEIGHT[@HZ]`).
- `OBLIVION_ONE_KMS_MODE` selects the KMS API (`auto`, `atomic`, `legacy`).
- `OBLIVION_ONE_NATIVE_APP_GPU` selects the GPU policy for launched clients.
- `OBLIVION_ONE_SHELL_COMMAND` starts the session shell.
- `OBLIVION_ONE_PERF_LOG=1` enables structured native performance logs.

Presentation and runtime policies (`off`, `auto`, `force` unless noted):

- `OBLIVION_ONE_KMS_COMMIT_WORKER`
- `OBLIVION_ONE_RENDER_WORKER`
- `OBLIVION_ONE_TRIPLE_BUFFERING`
- `OBLIVION_ONE_DIRECT_SCANOUT` (`auto` or `off`)
- `OBLIVION_ONE_VRR` (`off`, `auto`, `on`)
- `OBLIVION_ONE_TEARING` (`off` or `auto`)
- `OBLIVION_ONE_CURSOR` (`auto`, `hardware`, `software`)
- `OBLIVION_ONE_SCHEDULING_QOS` (`off`, `auto`, `require`)
- `TYPHON_XWAYLAND` (`satellite` by default; `off`, `base`, `lazy`, `eager`)

`force` never bypasses a capability blocker. Triple-buffering force can fall back to double buffering; KMS commit-worker force fails if the required worker cannot start. See [Native session](docs/NATIVE_SESSION.md) for policy-specific behavior. Invalid explicit worker and buffering values are configuration errors.

The compositor command accepts `--check`, `--socket`, and an application after
`--`. Former product-mode commands and backend flags are intentionally rejected.

## Architecture in short

- **Presentation pipeline.** A predictor estimates render and submit cost per
  refresh, the frame scheduler targets a presentation opportunity, and the KMS
  worker submits the atomic commit at the planned wake time. Primary,
  cursor-plane, and direct-scanout commits are modeled as separate service
  classes.
- **Buffering.** Triple buffering is a bounded credit on top of double
  buffering, granted and revoked from overlap and miss evidence. It never
  retargets a frame that is already armed.
- **Direct scanout.** Candidates are validated against scene, device, format and
  modifier, plane, generation, synchronization, cursor, and presentation state,
  and again by the kernel through `TEST_ONLY`.
- **Effects.** A render graph with damage-aware execution, blur fusion, and
  checkpoint caching. See [Effects](docs/EFFECTS.md).
- **Ownership contract.** Typhon owns compositor authority, protocol handling,
  scene and rendering, security, and KMS. The shell owns presentation and
  user-interface behavior. See [Architecture](docs/ARCHITECTURE.md).

## Current scope

The default native session uses one primary output. Experimental secondary heads can be enabled with `TYPHON_SECONDARY_HEADS=1`; bootstrap plans and presents additional heads on the selected card, but full hotplug reconfiguration and multi-output hardware qualification remain incomplete. Do not infer multi-GPU support. Native color-management is not advertised; HDR is not supported. Direct Scanout is primary-plane based; separate split-primary/overlay composition paths are documented in [KMS worker](docs/kms-worker-p9.md) and remain subject to qualification. See [Known issues](docs/KNOWN_ISSUES.md).

## Development checks

```bash
cargo fmt --check
cargo check --all-targets
cargo clippy --all-targets -- -D warnings
cargo test
./bin/check-source-layout
```

The native session and SDDM integration remain experimental until they have
been validated on the target hardware and drivers.
