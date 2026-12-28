# Known Issues

## Minimize and restore runtime qualification is pending

Typhon prefers an exact, valid per-window Dock anchor. When none is published,
it resolves one positive-sized target at lifecycle admission: a recent pointer
is projected to the nearest edge of the presented window, and stale, unknown,
or off-output pointer coordinates use a deterministic target near the bottom
edge of the output. The chosen target is frozen in the retained visual group
for reversals and remembered in minimized window state until restore. A live
Dock anchor takes precedence for a fresh restore.

Missing source geometry, a renderable root, exact presentation generations,
valid surface ancestry, renderer support, visible output intersection, or
retained ownership still rejects the effect while preserving the existing
logical window action. Set `ASTREA_LIFECYCLE_DIAGNOSTICS=1` to emit bounded,
machine-searchable `typhon.lifecycle_admission` reasons. Explorer, Steam,
native Wayland applications, and managed XWayland applications have not been
qualified in a live compositor session for this checkout.

## Effects hardware qualification is deferred

The effects engine has deterministic model, graph, damage, resource, protocol,
and renderer-path coverage, but no real TTY/DRM performance run has been
recorded for this checkout. GPU timing, native presentation combinations, and
the 1920x1080@165 qualification matrix remain deferred. The procedure and
required evidence are in `docs/EFFECTS_QUALIFICATION.md`.

The first effects milestone is linear-sRGB-only. HDR, wide-gamut color
management, and trusted static texture assets are not advertised or accepted.

## Direct Scanout remains opportunistic

Direct Scanout is project-qualified for production automatic use and defaults
to `OBLIVION_ONE_DIRECT_SCANOUT=auto`. This does not qualify every buffer or turn
the feature into arbitrary hardware-plane composition. Runtime eligibility and
KMS proof remain exact for each candidate; an ineligible or rejected candidate
returns to composition.

The current path assigns the primary plane on the selected output. It does not
provide generalized overlay/underlay allocation, multi-output scanout,
cross-device or multi-GPU scanout, HDR/color-equivalence handling, arbitrary
scaling or transforms, arbitrary primary-plane blending, or unrestricted
formats and modifiers. Presentation mode and content type are part of the
Direct Scanout validation identity, so VRR and tearing are not blanket
exclusions: each still depends on its own eligibility and exact KMS validation.

The current candidate attempt is available only on the explicit Atomic
EGL/GBM path when effective KMS worker transport is active and a worker handle
is present. The runtime feature state also requires a healthy worker and a
native session that permits output. With worker `off`, Legacy KMS,
or `auto` falling back to synchronous submission, ordinary composition
continues safely and Direct Scanout stays configured without being attempted.
This path limitation is not a compositor failure. Each attempted candidate
still needs exact scene, device, plane, format/modifier, synchronization,
cursor, generation, presentation-state, `DirectPlaneValidationKey`, and KMS
validation evidence; rejection returns to composition. Runtime state, exact
blockers, validation-cache counters, and TEST_ONLY/submission counters report
that evidence without a global sticky candidate-qualified state.

## Native SDDM and TTY validation is incomplete

The native session is implemented and deterministic tests cover the planning,
KMS, input, rendering, presentation, recovery, and shutdown seams. Real TTY
and SDDM runs are still required across the supported DRM drivers before the
session can be considered production-ready.

## Native backend fallbacks remain conservative

The default scanout policy attempts native EGL/GBM and can fall back to CPU GBM
or dumb framebuffer paths. The fallback paths are useful for recovery and
diagnostics but do not provide the same performance envelope as the normal
GPU path. Hardware cursor policy can similarly fall back to software unless
hardware cursor use was explicitly required.

## XWayland is enabled by default but not broadly real-application-qualified

Satellite is the default on-demand XWayland backend. The native managed
XWayland/XWM path is available with `TYPHON_XWAYLAND=lazy` and starts on the
first local display connection. `TYPHON_XWAYLAND=off` disables it, `base` arms only
the foundation service, and `eager` starts the managed profile during
bootstrap. The managed XWM lifecycle, bidirectional CLIPBOARD and
PRIMARY transfer, and XDND in both directions are implemented. Runtime RandR
output publication and X11 cursor ownership integration remain incomplete,
and broad real-application interoperability qualification is still pending.
See [XWayland](XWAYLAND.md) and
[XWayland interoperability qualification](XWAYLAND_INTEROP_QUALIFICATION.md)
for the implemented scope and qualification boundary.

## Experimental secondary outputs and color limits

One primary output is the default. Experimental secondary heads (`TYPHON_SECONDARY_HEADS=1`) have bootstrap modesets, independent head state, logical outputs and presentation work on the selected card. Connector hotplug observation and inventory exist, but full live head reconfiguration is not implemented. Cross-output input, layout and presentation combinations still require hardware qualification; no multi-GPU support is established. The color-management implementation supports sRGB primaries and sRGB/gamma 2.2 transfer functions only; the native profile does not advertise it. HDR is not supported.

## Protocol and input scope

The native profile exposes pointer gestures, text-input-v3, input-method-v2,
virtual keyboard, session lock, ext image-copy-capture, ext foreign toplevel
list, and wlr foreign toplevel management alongside the Astrea protocols.
Tablet input remains unsupported. Virtual keyboards use a validated independent
XKB keymap and modifiers, with physical keymap restoration on handoff, focus
changes and destruction. Input-method and virtual-keyboard creation requires
an authenticated Astrea shell or a trusted same-UID executable; virtual
injection and input-method grabs are disabled on the lock screen.
See [privileged protocol policy](wayland/PRIVILEGED_PROTOCOLS.md). WLR foreign toplevel parent events and surface-local minimize hints are supported.
The authenticated Astrea Dock anchor takes precedence. XDG dialog modal hints
redirect focus from the parent to a visible modal child; client-side filtering
of pointer events remains the application's responsibility.

wlr-screencopy supports output and region capture, including DMA-BUF where
qualified. ext image-copy-capture supports output capture and window capture;
window capture supports DMA-BUF on Atomic GLES, with SHM fallback on other
backends. Real client/hardware qualification is pending. See [screen capture](screen-capture.md)
and [the protocol source manifest](wayland/PROTOCOL_SOURCE_MANIFEST.md).

## Application-specific graphics warnings

Some Chromium-based clients may choose a Vulkan path and print a client-side
warning while Typhon continues using native EGL/GLES. The compositor preserves
application arguments and does not silently rewrite that client policy.

## Native input fallback permissions

Without a working seat-managed libinput path, Typhon may use a direct libinput
or raw evdev fallback when permissions permit. The launcher warns when the
configured input group is unavailable. Physical device permissions and seat
ownership still need validation on the target session manager.

## Clipboard and driver coverage

Protocol coverage and DRM-driver behavior continue to require validation on
real hardware. These are native compositor issues and do not have a separate
host-window execution mode.
