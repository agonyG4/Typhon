# Typhon modern XWayland profile

Typhon's modern XWayland implementation is a local-only profile that is
available as an explicit opt-in in lazy mode. It does not claim support for X11 applications
until the managed profile is running; the compositor remains usable when
XWayland is absent, crashes, or is rejected by the protocol checks.

## Modes

`TYPHON_XWAYLAND` accepts these values:

- unset or `satellite` (the default): use external xwayland-satellite, started
  on the first local display connection. The standard launcher verifies
  `--test-listenfd-support` before exposing X11; if the probe fails it continues
  in Wayland-only mode. `TYPHON_XWAYLAND_SATELLITE_BINARY` overrides the binary.
- `lazy`: enable the native managed profile. The service starts
  on the first local display connection and exports `DISPLAY` and
  `XAUTHORITY` only after the private XWayland client, committed shell
  binding, and XWM startup have all completed for the same generation.
- `off`: no display lease, no XWayland process, and Wayland-only application
  environments.
- `base`: allocate the authenticated display lease and arm the foundation
  service. This is for development and readiness diagnostics; it is never
  exported to normal application launches.
- `eager`: use the same managed startup path during bootstrap. This is useful
  for diagnostics and integration tests.

An unrecognized value prints a warning and resolves to `off`.

`TYPHON_XWAYLAND_BINARY` may point at a test or development XWayland binary;
the production default is `Xwayland` resolved through `PATH`.
`TYPHON_XWAYLAND_LOG=1` forwards the bounded XWayland stderr ring.

## Security and readiness

The following authentication and readiness details describe the native profile.
Satellite uses the local listening sockets but currently does not export an
Xauthority cookie.

Each enabled service owns one display number, its lock, both local Unix
listeners, and a private `0600` Xauthority file under
`$XDG_RUNTIME_DIR/typhon/xwayland/`. TCP listeners and inherited host
`DISPLAY`/`XAUTHORITY` values are not used. XWayland receives a private
`WAYLAND_SOCKET` and explicitly mapped listener, WM, and `displayfd`
descriptors.

A generation is ready only after `displayfd` reports the leased display and
the exact private Wayland client binds `xwayland-shell-v1`. Managed startup
then requires the pure-Rust XWM connection and Composite. XFixes, Shape,
RandR, and Sync are optional; their absence does not block `Running`, and
their adapter/model foundations are not advertised as end-to-end application
support. Old generations cannot satisfy a newer readiness barrier.

Surface association uses committed `WL_SURFACE_SERIAL` values only. There is
no `WL_SURFACE_ID` fallback. External X11 CLIPBOARD and PRIMARY offers are
published to Wayland clients and data-control consumers, including direct
properties and incoming INCR payloads. Wayland CLIPBOARD and PRIMARY ownership
and SelectionRequest serving are implementation-active after server-confirmed
ownership. Bidirectional CLIPBOARD/PRIMARY transport is implemented, and XDND
drag-and-drop is implemented in both directions (see [XWayland](XWAYLAND.md));
native interoperability qualification remains pending F11-D.

## Application testing

The managed launch environment is narrow and opt-in. It removes stale host
X11 routing before applying the service-owned `DISPLAY`, `XAUTHORITY`, and
Wayland-first toolkit settings. To test a toolkit's X11 path, use its own
documented override in the diagnostic launch environment, for example
`GDK_BACKEND=x11`, `QT_QPA_PLATFORM=xcb`, or `SDL_VIDEODRIVER=x11`.

With `TYPHON_PREFER_WAYLAND=1` (default), the launcher also supplies
`--ozone-platform-hint=auto` to recognized Electron/Chromium executable names
(older runtimes honor the hint; modern runtimes use the Wayland session environment),
and `--ozone-platform=wayland` to ChatGPT. Explicit Ozone switches are
preserved (including `--ozone-platform=x11`), and unknown executables,
headless and internal subprocess launches are unchanged. Set
`TYPHON_PREFER_WAYLAND=0` to disable this argv policy. Shell wrappers or
applications launched outside Typhon are not rewritten.

The same Wayland preference defaults `PROTON_ENABLE_WAYLAND=1` in the
Typhon session and its app children. Compatible Proton forks inherit it
through Steam. Set `TYPHON_PREFER_GAME_WAYLAND=0` before starting the session
to disable the automatic gaming default while keeping desktop preferences.
Explicit `PROTON_ENABLE_WAYLAND` or `PROTON_USE_WAYLAND` values are not
overwritten; a game can opt out via `PROTON_ENABLE_WAYLAND=0 %command%`
(unless its Proton build or an explicit alias overrides it). Restart Steam
if it was running before the session environment changed. Native Wine
Wayland may affect Steam Overlay/Input or game compatibility. This is not
exported to the shared systemd/D-Bus user manager or other desktop sessions.

The current implementation supports bidirectional CLIPBOARD/PRIMARY transport
and bidirectional XDND. Native interoperability qualification remains pending
F11-D. Legacy rootful/TCP clients, XEmbed, mixed-DPI scaling, and
application-specific compatibility workarounds are not supported.

## Diagnostics

The XWayland metrics track state transitions, generations, lazy triggers,
startup duration, readiness failures, crashes/backoff, stale reactor events,
unauthorized shell binds, association commits/removals, XWM event budget
exhaustion, resize synchronization, and cleanup. Authentication cookies and
raw inherited descriptor contents are never logged.
