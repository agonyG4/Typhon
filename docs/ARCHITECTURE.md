# Typhon Architecture

Typhon has one native physical desktop runtime (TTY/SDDM):

```text
main
  ↓
native bootstrap
  ↓
NativeRuntime
  ├─ libseat / seat session
  ├─ DRM / KMS
  ├─ EGL/GBM or native CPU fallback
  ├─ native input and cursor
  ├─ Wayland server and compositor state
  └─ session shell and client launches
```

The binary binds the owned Wayland server, then enters native bootstrap. The
bootstrap discovers the seat and DRM target, opens KMS, selects a connector and
mode, initializes scanout and rendering, opens input, and transfers ownership
to `NativeRuntime`. A failure is returned with the native phase that failed;
there is no alternate runtime to hide that failure.

The explicit headless agent runtime is a separate entry point in src/headless/, with its own compositor instance, CPU/GPU paths and session environment. It does not act as a fallback for native startup. See [Agent runtime](AGENT_RUNTIME.md).

## Source boundaries

- `src/compositor/` owns the Wayland server, protocol dispatch, compositor
  state, surface lifecycle, output description, and frame planning.
- `src/native/` owns reusable event-loop, DRM, KMS, explicit-sync, and
  scheduling primitives.
- `src/native_output/` owns the native runtime, input adapters, output target,
  cursor, damage, scanout, shell launch, presentation, recovery, and shutdown.
- `src/egl_renderer.rs` is the shared native EGL/GLES renderer façade and
  orchestration boundary. `SceneRenderState` owns ordinary scene execution,
  output, and checkpoint state; `EffectRuntime` owns effect execution and its
  pooled resources; `egl_renderer/lifecycle/` owns retained lifecycle visual
  capture plus Lamp and Squash rendering state; `egl_renderer/resources/`
  owns ordinary surface, DMA-BUF, and UI image resources.

  `RendererResourceState` composes `SurfaceResourceStore`,
  `DmabufResourceState`, `UiResourceStore`, and reusable upload scratch.
  Consumers receive a stack-only `ResourceTextureView` for ordinary texture
  lookup. Lifecycle retained textures remain in `LifecycleVisualStore` and are
  resolved through the effect resource pool; they are composed with ordinary
  sources only at `SceneTextureSources`. `egl_renderer/scene/` contains scene
  cache identity and shared ordinary/Lamp/Squash command construction;
  `checkpoint.rs` defines the causal snapshot data model while frame execution
  builds graph-aware causal values. `egl_renderer/egl_support/` contains
  stateless native config, GLES context, and presentation helpers. The root
  keeps renderer construction, capture, presentation completion, and explicit
  teardown as the native-facing façade. `egl_renderer/frame/` coordinates
  begin-frame setup, resource preparation, scene/damage preparation, graph and
  repaint planning, consumer realization, execution, and outcome settlement.
  Its `FramePipeline` is a short-lived borrow over those persistent owners; it
  owns no renderer state between frames.
- `src/session/` describes native seat, input, output, and SDDM prerequisites.
- `src/core/` contains reusable geometry and the typed identifiers
  (`WindowId`, `OutputId`, scene node ids) shared by the window manager and
  native-independent tests.
- `src/effects/` owns the trusted effect registry, parameter and validation
  model, and the effect render graph with its damage, sampling-footprint,
  demand-planning, and checkpoint-pruning logic. `src/egl_renderer/effects/`
  is the GLES executor for that graph.
- `src/blur_policy/`, `src/material/`, and `src/material_program/` own the blur
  assignment rules, the persisted global material configuration, and the
  material program catalog. `src/gpu_residency/` holds GPU resource and scratch
  telemetry.
- `src/xwayland/` owns the managed XWayland service and the pure-Rust XWM
  (`xwm/`): window management, selection and XDND bridges, and the private
  display, authentication, and readiness lifecycle.
- `src/wm/` is the window-manager model (workspaces, special workspaces, window
  management state, and the dwindle layout under `wm/layout/`).
- `src/animation_control/` and `src/presentation_animation/` own persisted
  animation configuration and the presentation animation engine.
- `src/render_backend/` defines the render backend kind and buffer identity
  types, with EGL/GLES and native EGL/GBM backend modules.
- `src/control.rs`, `src/control_snapshots.rs`, and the `astrea_*` modules
  implement the `astrea.control` transport and Typhon's private Wayland
  protocols (effects, background-effect coverage, screen capture, shell auth,
  shell control, shortcuts, and toplevel management); their XML lives in
  `protocols/`. `src/astreactl/` is the command-line client.
- `src/cursor_*.rs` and `src/keyboard_persistence.rs` own the compositor cursor
  and persisted keyboard state.
- `src/bin/` holds the `astreactl` client and the helper executables
  `typhon-launch`, `astrea-shell-control-bridge`, and `astrea-shortcut-bridge`.

The source-layout check enforces size limits, connected white-box test trees, the controller physical/semantic import boundary and the architecture include! prohibition. See [Source Layout](SOURCE_LAYOUT.md) for exact scope and current status.

## Additional runtime boundaries

- src/headless/ owns the separate agent workspace runtime, environment, control, viewer and CPU/GPU capture paths.
- src/compositor/agent_input.rs, agent_control.rs and agent_pointer.rs own native agent grants, targeted client input and the renderer-only pointer, not the physical human seat.
- src/power_idle.rs and src/power_idle/ implement idle and game policy; see [README](../README.md#idle-power).
- The GPU memory-pressure advisory currently in the working tree is metadata, not allocation authority. Render owners retain resource lifetime and bounded maintenance authority. See [control plane](control-plane.md).

## Pointer constraint runtime authority

`PointerConstraintRuntimeState` is the single persistent owner of protocol
constraint records, pre-commit surface mutations, active lock/confine routing,
backend constraint identities, generation counters, and lock-release
position-settlement tracking. Surface-commit mutations transfer into
`SurfaceTransactionState` as captured transaction data and return to the
runtime owner when publication makes them effective:

```text
pointer constraint protocol request
        ↓
PointerConstraintRuntimeState pending mutation
        ↓ wl_surface.commit capture
SurfaceTransactionState captured mutation
        ↓ transaction publication
PointerConstraintRuntimeState committed constraint state
        ↓
CompositorState focus / topology / region / cursor / backend orchestration
```

The runtime owner does not own pointer focus, spatial caches, cursor
visibility, or the native request transport queue. Absolute-motion filtering
uses the matching active backend identity and generation from the runtime
owner; relative-pointer routing remains in input dispatch.

The existing `pending_locked_pointer_reveal` name is retained for a follow-up
rename to settlement: it tracks final pointer-position settlement after
unlock, not cursor visibility. Its generation-qualified backend restore,
client-warp observation, and dispatch grace behavior remain independent of
cursor-source selection.

Pointer constraints control pointer motion and routing. They do not control
cursor image visibility. Cursor visibility is selected independently from
client cursor state, compositor interaction overrides, DnD state, and fallback
policy. A locked pointer suppresses absolute pointer motion while relative
motion continues, but the selected client cursor surface or shape remains
visible unless an independent cursor request or override changes it.

Assigning `SurfaceRole::Cursor` changes how a `wl_surface`'s current content is
presented; it does not discard that content. If the client commits a buffer
before `wl_pointer.set_cursor`, Typhon adopts the current committed content
into cursor presentation without requiring another client commit. The cursor
keeps its ordinary cursor-content ownership outside the desktop scene.

## Effective XDG window geometry

The compositor has one logical authority for native XDG window geometry.
Pending explicit requests are double-buffered protocol state and do not affect
current rendering, window management, hit testing, popup placement, resize, or
restore behavior before their `wl_surface.commit` is published.

A committed explicit request with no positive committed surface-tree bounds is
kept in `AwaitingBounds` as a client-compatibility policy. It is not effective
geometry, and this deferred resolution is not a protocol requirement. When
positive bounds become available, Typhon intersects the request once with the
bounding rectangle of the committed root `wl_surface` and its real
`wl_subsurface` descendants. A successful result is `ExplicitEffective` and
stays frozen until another explicit request commits. A usable tree with no
positive intersection is an invalid XDG window geometry and follows the XDG
protocol-error path.

If the client has never established explicit geometry, `ImplicitSurfaceTree`
geometry dynamically follows committed logical dimensions and committed
subsurface positions throughout the real `wl_subsurface` tree. XDG popups,
buffer-position offsets, server decorations, and presentation transforms are
not part of these bounds.

Synchronized `wl_surface.commit` tree updates publish geometry only after all
committed root and child state in that transaction is installed. Immediate
topology changes such as `wl_subsurface.destroy()` are a separate mutation
class: they capture the owner root, effective geometry, and affected subtree
before detaching the role, then derive geometry from the resulting live tree.
Both mutation classes use the same Effective XDG Window Geometry authority.

An immediate topology mutation is not a `wl_surface.commit`. It carries no
synthetic commit sequence, ACK boundary, or configure-response evidence. It
does not advance an ACK fence or qualify a pending normal restore response.
If explicit effective geometry is already established, removing a subsurface
does not reclamp it. Removed surfaces leave the live scene and logical
minimized-surface retention before the topology publication completes.

Topology and geometry-derived state converge before the mutation publishes
its scene/render generation. This keeps the root render assignment, popup
placements, ActiveScene origins, output membership, and pointer hit state
consistent with the resulting surface tree.

Wayland buffer damage describes changed content, not initialized pixels. Fresh
DMA-BUFs with partial damage are admitted normally once their protocol and acquire
dependencies are ready. The legacy client-corruption workaround is disabled by
default; set `TYPHON_PARTIAL_PRESENT_HOLD=1` before compositor startup only for
A/B diagnosis. It may introduce latency and does not validate pixel contents.

The canonical window-frame placement is the top-left of effective XDG
geometry; root `wl_surface` render placement compensates for the geometry
origin:

```text
root_render_origin = canonical_frame_origin - effective_xdg_geometry_origin
```

Canonical window-frame placement and root-buffer render placement are distinct.
Buffer offsets are presentation state and are not part of XDG window geometry.

## Blur and material ownership

`ext-background-effect-v1` is a semantic per-surface blur request. It carries
no intensity, radius, pass count, noise, shader, or material implementation.
Typhon's `BlurAssignmentResolver` decides which surfaces receive the canonical
background blur. Typhon's `MaterialConfiguration` owns the global appearance
of that blur and is persisted at
`$XDG_CONFIG_HOME/AstreaOS/typhon/material.json` (or the normal HOME config
fallback) using the same private, bounded, atomic persistence policy as
Animations.

The compositor resolves the versioned configuration through the single
`MaterialCurveV1`, builds the canonical Backdrop → Dual Kawase Blur →
ColorMatrix → Noise effect graph, and publishes it as an effect-registry
generation. That generation participates in existing effect damage and
sampling-footprint planning. Visible effect instances remain the composition
and Direct Scanout blocker; stored material configuration alone creates no
instance. With no visible effects the renderer keeps its legacy scene path.

The public typed commands are `material.config.get` and
`material.config.set` on the existing `astrea.control` v1 transport. Eclipse
does not write material renderer configuration to `theme.json`.

`MaterialSnapshot.capabilities` is runtime-confirmed permission to change the
Advanced blur, saturation, and noise overrides. It does not describe
persistence support, client-requested blur support, or raw renderer features.
`AtomicEglGbm` and `NativeEglGbm` currently report all three overrides
available; `Gbm` and `Dumb` report them unavailable. An unavailable override
already persisted by the user is preserved when unchanged and may always be
cleared. Material position remains editable on every backend.

The complete Trusted Effect Registry is distinct from the global Material
Program Catalog. The catalog includes only validated `OnDamage` effects with
at least one `Backdrop` source, no `TargetContent` or `StaticTexture` source,
and `UniformOnly` declared parameters. `system.background_blur` remains the
default and fallback. Requested selection is stored in the separate private
`material-program.json` file; effective fallback and renderer availability are
derived from the current immutable registry generation and active scanout
backend. Phase 2A `MaterialConfiguration` continues to update the built-in
program without changing the requested or effective trusted-local selection.
The public semantic background-effect request still carries blur intent only; Typhon chooses the effective material program for visible assignments. The authenticated private coverage protocol is version 5: analytic shape, opacity (v2), fixed Dual Kawase depth (v3), Liquid Glass (v4) and lens style (v5). A fixed-depth override uses plain blur rather than global saturation/noise. Final-composite refraction expands demanded source coverage when necessary. It cannot broaden the public committed region or accept arbitrary client shaders. See [coverage protocol](wayland/ASTREA_BACKGROUND_EFFECT_COVERAGE_V1.md).

## Native output choices

These are implementation choices inside the native product, not product
modes:

- atomic KMS or legacy KMS;
- native EGL/GBM, CPU GBM, or dumb framebuffer scanout;
- hardware or software cursor;
- accelerated or CPU-only application launch policy.

Atomic output ownership

On every effective Atomic KMS backend, the primary and cursor planes are one
output state. This includes the explicit EGL/GBM scanout, opaque EGL/GBM
compatibility, CPU GBM, and any asynchronous dumb-framebuffer pageflip path.
Discovery is part of the effective KMS startup plan: it enables universal
planes, selects a CRTC-compatible ARGB8888 cursor plane when available, records
its original property snapshot, and reads the cursor size capabilities with a
64×64 fallback. The cursor owner uses a pageflip-safe CPU/dumb ARGB buffer and
AddFB2; it never calls legacy cursor ioctls. NVIDIA therefore follows the same
visible hardware-cursor path when a linear cursor buffer is available, and
otherwise falls back visibly to a software cursor.

One output commit authority serializes composited-primary, direct-primary, and
cursor-only Atomic commits and owns the token, DRM generation, CRTC, and
watchdog for all three kinds. The bounded Atomic lane has one kernel-submitted
position plus one ordered worker-queued-next position. The worker may prepare
the later job while the earlier commit waits for its pageflip, but it cannot
submit that job to the kernel until the earlier pageflip is confirmed.
Compatibility scanouts use the same kernel authority whenever their effective
KMS backend is Atomic, without using the explicit three-slot primary pipeline.

The explicit compositor output pool is fixed at exactly three slots. Its
authoritative presentation snapshot contains at most one confirmed current
primary and at most two future primary transactions. A cursor-only commit uses
a commit-lane position but does not count toward primary future depth or occupy
a prepared compositor slot. A direct primary counts toward future-primary
depth but owns its client framebuffer lease rather than a compositor slot.
Cursor-only completion promotes cursor state only; it does not complete
compositor frame batches, presentation feedback, damage, or Direct Scanout
transitions. Cursor movement is coalesced behind the pending primary or cursor
commit. Primary and cursor state are validated together with `TEST_ONLY`, and
framebuffer ownership ends only at the matching pageflip (or through
generation-aware recovery).

Triple-buffer pacing is transaction-owned. The scheduler owns demand and
deadline wakes, the adaptive controller owns Double/Triple policy and
hysteresis, and immutable `OutputTransaction` records own targets, plane/sync
plans, content identity, and protocol obligations. The scheduler reads these
owners through `OutputPipelineSnapshot`; it does not mirror ready, worker,
kernel, or pageflip identities. Reactive Double never prepares a compositor
frame behind a queued primary. Predictive Triple may prepare or worker-queue
one later primary, but never creates a third future primary or grows the
three-slot pool.

Direct Scanout is project-qualified for production automatic use and defaults
to `OBLIVION_ONE_DIRECT_SCANOUT=auto`. The current candidate attempt is limited
to the explicit Atomic EGL/GBM scanout with effective KMS worker transport, a
present healthy worker, and a session that permits output. If worker transport
is off, Legacy KMS is selected, or worker `auto` falls back to synchronous
submission, ordinary composition continues safely and Direct Scanout remains
configured without an attempt. The KMS worker doctor entry owns worker startup
degradation reporting.

Runtime `FeatureState` describes feature-path readiness: `Available` means the
runtime path can attempt a candidate, even when no direct candidate is visible;
`Active` means a Direct Scanout primary is currently presented. Neither state
qualifies a candidate. Each candidate is validated independently through
semantic analysis, its exact `DirectPlaneValidationKey`, the matching
validation-cache entry or required KMS `TEST_ONLY`, real submission, and
pageflip-owned framebuffer lifetime. Failed or ineligible candidates return to
composition. Legacy cursor ioctls are a Legacy-KMS-only implementation detail;
compatibility scanouts never combine an Atomic primary with a legacy cursor
owner.

Current source anchors for this boundary are
`src/native_output/scanout/direct_policy.rs`,
`src/native_output/scanout/direct_validation.rs`,
`src/native_output/runtime/cycle_dispatch.rs`,
`src/native_output/runtime/presentation_cycle.rs`, and
`src/native_output/scanout/atomic_egl_gbm/direct.rs`.

The effective KMS cursor state is centralized: software fallback, a latched
cursor-plane failure, and an unsupported client cursor keep the Atomic cursor
plane disabled until explicit recovery. Hidden logical cursor movement still
updates the next show position but is KMS-equivalent to the current hidden
state, so it does not create disabled-plane commits. Visible cursor planes
normalize alpha to the advertised maximum and use the discovered premultiplied
blend enum when present.

All compositor-owned pointer paths consume one immutable XCursor image loaded
at startup, including software composition, EGL fallback, Atomic cursor-plane
uploads, and Legacy cursor uploads.

While a valid Direct Scanout candidate remains active, predictive render-ahead
cannot select a composed primary path. Pointer movement selects a cursor-only
commit when the effective hardware cursor is usable, and an unchanged direct
scene is idle. A hidden pointer keeps Direct Scanout eligible even without a
hardware cursor. Popups, overlays, software cursors, unsupported client
cursors, and other genuine scene changes force one composited fallback; closing
them permits the next eligible direct re-entry.

The server initially advertises the safe native protocol set. GPU buffer
protocols are enabled only after the active native scanout backend is known.

## Experimental additional outputs

With `TYPHON_SECONDARY_HEADS=1`, bootstrap plans additional connector/CRTC/plane combinations, creates separate Atomic EGL/GBM heads and publishes logical outputs; failures withdraw the affected secondary head without replacing the primary. The runtime services parked heads and publishes their pointer regions. Live connector reconfiguration and hardware qualification remain incomplete. Pointer-region code does not prove complete input/focus behavior. Source: src/native_output/runtime/{secondary_head,output_head,output_hotplug}.rs.

## Surface geometry and decoration ownership

Managed XDG game windows use server-side decorations outside fullscreen when
the root surface commits `wp_content_type` Game or the app ID matches
`steam_app_` followed by a nonzero decimal ID. This also covers games exposed
by xwayland-satellite with that app ID. Other native games need one of these
signals to receive the automatic policy. Decoration objects still switch only
through their configure, acknowledgement, and surface commit lifecycle.

`SurfaceTopologyState` owns canonical applied `SurfacePlacement` plus pending,
latched, and committed subsurface stack order. Live `wl_subsurface` relationship
identity, sync phase, and pending position remain in `SurfaceTransactionState`;
a registered relationship is not applied placement until its parent commit is
published. `RenderableSurface::placement` remains the synchronized render
projection for live content. Rendering, hit testing, popup placement, resize,
and normal restore query the topology owner or consume that render projection.

Native XDG toplevels consume the central Effective XDG Window Geometry result.
Once an explicit request becomes effective, its clamped rectangle remains the
persistent authority until a new explicit request commits. A toplevel without
effective explicit geometry uses the current logical bounds of its root surface
and real `wl_subsurface` descendants; this implicit result follows committed
tree changes and immediate topology mutations without becoming stored explicit
state.

An XDG popup's configured position is relative to its parent surface's
effective XDG window-geometry origin. Typhon stores popup `SurfacePlacement`
relative to the parent `wl_surface`, so effective origin changes require a
pure internal coordinate rebase that preserves the configured popup window
position. This `SurfacePlacement` maintenance is separate from reactive popup
reconfiguration: only the reactive constraint-policy path reruns popup
constraints and sends a configure. A non-reactive popup is rebased without
automatic reconstraining or configure events.

Decoration ownership is negotiated per XDG toplevel through
`zxdg_decoration_manager_v1`. Explicit client-side mode leaves the client
pixels untouched; explicit server-side mode and an unset mode with a live
decoration object use the compositor-owned MacTahoe-Dark frame. A toplevel
without a decoration object remains client-side. Fullscreen suppresses the
visible server frame, while maximized windows retain the titlebar and drop the
floating border.

The geometry, input, CPU scene compositor, GLES command builder, and XWayland
`_NET_FRAME_EXTENTS` publisher consume the same `DecorationLayout`. Titlebar
buttons capture the exact `WindowId`, titlebar double-click toggles maximize,
and resize hit regions are interaction-only extents around the visible frame.
Themes are declarative, bounded JSON packages searched below
`$XDG_DATA_HOME/astrea/typhon/decorations/<name>` (with config and system
fallbacks), with selection persisted in
`$XDG_CONFIG_HOME/AstreaOS/typhon/decoration.json`. The built-in first theme is
`MacTahoe-Dark`; `astreactl decoration status|list|set-theme|reload` controls
the active snapshot and render generation.

Synthetic opaque backing is an explicit XWayland compatibility behavior only:
it is permitted for a confirmed XWayland root with an active visual aperture
when stale opaque X11 content needs a covered target. Native Wayland surfaces,
including absolute-root CSD surfaces with transparent pixels, never receive
that backing. CPU scene composition, GLES command generation, server-frame
inspection, and damage planning use the same identity-gated predicate.

## Input and shell launch

Native input translates libinput or raw evdev events into compositor actions.
Astrea Shell shortcut events are dispatched to registered protocol owners first.
Only a zero-owner `spotlight_toggle` or `alt_tab_next` press may resolve an
optional external fallback. If that fallback cannot spawn, Typhon records and
logs `fallback_spawn_failed`, consumes the binding, and continues running.

Client launch policy removes host activation/display routes and sets Typhon's
Wayland socket. The managed XWayland service supplies its own private
display environment; clients do not inherit a host X11 display. With
`TYPHON_XWAYLAND` unset the service uses on-demand Satellite; `lazy` opts into
the native managed profile and `off` disables XWayland. This policy affects child
environments only; it never chooses the compositor runtime.

## Session boundary

TTY and SDDM are the supported launch environments. Running from a normal
terminal inside another graphical session is unsupported as a native session:
seat, DRM, KMS, renderer, or input acquisition may fail and the resulting
diagnostic identifies the native phase. Inherited graphical-session variables
do not trigger a host-backed compositor.
