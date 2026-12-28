# Typhon Wayland Protocol Source Manifest

This manifest records the normative inputs used for the advertised Core and
stable `xdg-shell` contract audit. All repository paths below are relative to
the checkout. Cargo registry paths are written as reproducible crate-relative
paths; the locked crate version and XML SHA-256 identify the exact input.

## Repository baseline

- Repository: checkout root (no machine-specific path)
- Recorded branch: `main`
- Actual starting `HEAD`: `321090e48909fd83fedf9c22d1982d081ca894af`
- User-supplied baseline: `f8b2997466e9c68623f0572fbf1a71ee297afae6` (an ancestor of the actual starting HEAD)
- Actual starting worktree: intentionally dirty; the complete pre-existing
  compliance, Atomic KMS, explicit-sync, frame-owned release, orientation,
  and pacing edits were preserved in place. The exact initial status/diff was
  recorded by the task runner before this checkpoint.
- The supplied native Atomic EGL/GBM, explicit-fence, framebuffer-origin,
  frame-owned release, callback-ownership, and adaptive-buffering changes are
  treated as protected regardless of whether they are committed in this tree.

## Locked Rust protocol stack

| crate | version | Cargo.lock checksum |
|---|---:|---|
| `wayland-backend` | 0.3.15 | `2857dd20b54e916ec7253b3d6b4d5c4d7d4ca2c33c2e11c6c76a99bd8744755d` |
| `wayland-server` | 0.31.14 | `0dde9c29be0f723a573977de51ee455bf3dfa03652730a74f9dd3b337e374d75` |
| `wayland-client` | 0.31.15 | `e3c36a0f861ad76d0901f2800b46321410d9f73f2ea88aac0650d86c32688073` |
| `wayland-scanner` | 0.31.10 | `9c324a910fd86ebdc364a3e61ec1f11737d3b1d6c273c0239ee8ff4bc0d24b4a` |
| `wayland-protocols` | 0.32.13 | `23d0c813de3daa2ed6520af85a3bd49b0e722a3078506899aa9686fea58dc4b6` |
| `input` | 0.10.0 | `f9793345a65d71317763a33066b5d8351f8760dde8d4930fe9e39b5f14a7959d` |
| `wayland-protocols-wlr` | 0.3.12 | `eb04e52f7836d7c7976c78ca0250d61e33873c34156a2a1fc9474828ec268234` |

## Exact XML and generated-source paths

### Core and generated core interfaces

- Core XML: `wayland-server-0.31.14/wayland.xml`
- Client-side core XML copy used by generated test proxies:
  `wayland-client-0.31.15/wayland.xml`
- Core XML SHA-256 (both copies):
  `cc860987e54f8d85c940e97fa1270c69b6e4ad31fbcf5a7f00107ce1157f5e07`
- Server generator invocation: `wayland-server-0.31.14/src/lib.rs:114-123`
- Client generator invocation: `wayland-client-0.31.15/src/lib.rs:212-221`

### Native scroll metadata source

- Locked libinput Rust wrapper: `input-0.10.0/src/event/pointer.rs`
- Source SHA-256: `7716bec599aa37d43abb9061cc55c97a9393b422989206ce33c094588a1ebbb8`
- The audit uses `PointerEvent::ScrollWheel`, `ScrollFinger`, and
  `ScrollContinuous`, including `time_usec`, `scroll_value`, and
  `scroll_value_v120`; the deprecated `Axis` event is retained as unknown
  source compatibility. Wheel v120 values are preserved for
  `wl_pointer.axis_value120` clients and accumulated independently by
  libinput device and horizontal/vertical axis for legacy
  `wl_pointer.axis_discrete` clients (120 units equals one step).

### Stable, staging, and already-advertised extension XML

- `xdg-shell`: `wayland-protocols-0.32.13/protocols/stable/xdg-shell/xdg-shell.xml`
- `xdg-dialog`: `wayland-protocols-0.32.13/protocols/staging/xdg-dialog/xdg-dialog-v1.xml`
- `viewporter`: `wayland-protocols-0.32.13/protocols/stable/viewporter/viewporter.xml`
- `presentation-time`: `wayland-protocols-0.32.13/protocols/stable/presentation-time/presentation-time.xml`
- `linux-dmabuf`: `wayland-protocols-0.32.13/protocols/stable/linux-dmabuf/linux-dmabuf-v1.xml`
- `fractional-scale`: `wayland-protocols-0.32.13/protocols/staging/fractional-scale/fractional-scale-v1.xml`
- `color-management`: `wayland-protocols-0.32.13/protocols/staging/color-management/color-management-v1.xml`
- `linux-drm-syncobj`: `wayland-protocols-0.32.13/protocols/staging/linux-drm-syncobj/linux-drm-syncobj-v1.xml`
- `pointer-warp`: `wayland-protocols-0.32.13/protocols/staging/pointer-warp/pointer-warp-v1.xml`
- `xdg-activation`: `wayland-protocols-0.32.13/protocols/staging/xdg-activation/xdg-activation-v1.xml`
- `cursor-shape`: `wayland-protocols-0.32.13/protocols/staging/cursor-shape/cursor-shape-v1.xml`
- `pointer-constraints`: `wayland-protocols-0.32.13/protocols/unstable/pointer-constraints/pointer-constraints-unstable-v1.xml`
- `relative-pointer`: `wayland-protocols-0.32.13/protocols/unstable/relative-pointer/relative-pointer-unstable-v1.xml`
- `primary-selection`: `wayland-protocols-0.32.13/protocols/unstable/primary-selection/primary-selection-unstable-v1.xml`
- `idle-inhibit`: `wayland-protocols-0.32.13/protocols/unstable/idle-inhibit/idle-inhibit-unstable-v1.xml`
- `xdg-decoration`: `wayland-protocols-0.32.13/protocols/unstable/xdg-decoration/xdg-decoration-unstable-v1.xml`
- `ext-data-control`: `wayland-protocols-0.32.13/protocols/staging/ext-data-control/ext-data-control-v1.xml`
- `ext-workspace`: `wayland-protocols-0.32.13/protocols/staging/ext-workspace/ext-workspace-v1.xml`
- `ext-background-effect`: `wayland-protocols-0.32.13/protocols/staging/ext-background-effect/ext-background-effect-v1.xml`
- `wlr-layer-shell`: `wayland-protocols-wlr-0.3.12/wlr-protocols/unstable/wlr-layer-shell-unstable-v1.xml`

Generated module routing used by the locked crates is in
`wayland-protocols-0.32.13/src/xdg.rs`, `src/wp.rs`, and
`src/protocol_macro.rs`, and in `wayland-protocols-wlr-0.3.12/src/lib.rs`.
Typhon’s local generated protocols are invoked from:

- `src/astrea_background_effect_coverage.rs` -> `protocols/astrea-background-effect-coverage-v1.xml`
- `src/astrea_shortcuts.rs` -> `protocols/astrea-shortcuts-v1.xml`
- `src/astrea_shell_control.rs` -> `protocols/astrea-shell-control-v1.xml`
- `src/astrea_toplevel_management.rs` -> `protocols/astrea-toplevel-management-v1.xml`
- `src/wayland_drm.rs` -> `protocols/wayland-drm.xml`

## XML hashes used by this audit

| XML | SHA-256 |
|---|---|
| Core `wayland.xml` (server/client copies) | `cc860987e54f8d85c940e97fa1270c69b6e4ad31fbcf5a7f00107ce1157f5e07` |
| stable `xdg-shell.xml` | `7ba7f9c8473deee674cb1f154a18abd0bb0cc072604fc055b0c15e459fc4c7df` |
| stable `viewporter.xml` | `dcb12279a03746301fe490aaed4b38a403485a925abfce2ccfceb644e104fe71` |
| stable `presentation-time.xml` | `dffac93bcb2bb1d8c385e72b8a8c2c0d4d79a336866322f3ba886dce2b27b1e2` |
| stable `linux-dmabuf-v1.xml` | `2735bb4589cbb364dfcb6a821dd3abbf0c0257956b716b9691718ddfd453df4c` |
| staging `cursor-shape-v1.xml` | `bb57d91e53a79dadab7c612dab87c233393cee73673feefa7442cfbfdd9aed2f` |
| staging `ext-workspace-v1.xml` | `9b449d9d5d40f6032eba9813d18093b84f249a2cf38d6755dec7bca7eb96b0f3` |
| staging `ext-background-effect-v1.xml` | `e463b7863c97d7be05489b52b15cd0b3a5d8290b51340f62023b47d03b4217e3` |
| WLR `wlr-layer-shell-unstable-v1.xml` | `87e0b9c837aecd6977f76f3c47d73088b7159871f5d979dc1840f6cadb5e2ed8` |
| Astrea `astrea-toplevel-management-v1.xml` | `e693df18b4da304378bf2e1f1a681a278ad25439c205a407303563e3f182f237` |

## Upstream comparison source

The primary comparison source for this checkpoint is the XML distributed in
the locked `wayland-server` 0.31.14 and `wayland-protocols` 0.32.13 source
packages. Those packages identify the upstream repositories as
`https://gitlab.freedesktop.org/wayland/wayland` and
`https://gitlab.freedesktop.org/wayland/wayland-protocols`; no unpinned live
checkout is mixed into the build. The stable `xdg-shell` revision used here is
the `wayland-protocols` 0.32.13 release source whose exact XML hash is recorded
above.

## Reproduction and regeneration

From a checkout with the locked Cargo.lock and an offline Cargo cache:

```text
cargo fetch --locked --offline
cargo fmt --check
cargo build --locked
sha256sum "$CARGO_HOME/registry/src/"*/wayland-server-0.31.14/wayland.xml
sha256sum "$CARGO_HOME/registry/src/"*/wayland-protocols-0.32.13/protocols/stable/xdg-shell/xdg-shell.xml
cargo test --lib output_production_model_runs_10_000_operations -- --test-threads=1
cargo test --lib dnd_production_state_seeded_model_runs_100_000_transitions -- --test-threads=1
```

The locked Wayland crates invoke `wayland-scanner` through their checked-in
`wayland_protocol!` macros during `cargo build`; no generated protocol source
is copied into the Typhon tree. Typhon-local XML is regenerated by the scanner
calls in `src/astrea_shortcuts.rs`, `src/astrea_shell_control.rs`, and
`src/wayland_drm.rs` during the same build.

## Typhon advertised global versions

The single source of truth is `src/compositor/protocols/versions.rs`, consumed
by registration in `src/compositor/server.rs` and `src/compositor/color.rs`.
The target contract is:

| global | advertised version | condition |
|---|---:|---|
| `wl_compositor` | 7 | always |
| `wl_subcompositor` | 1 | always |
| `wl_shm` | 3 | always |
| `wl_data_device_manager` | 4 | clipboard capability |
| `wp_viewporter` | 1 | always |
| `wp_fractional_scale_manager_v1` | 1 | always |
| `wp_presentation` | 2 | always |
| `zwlr_layer_shell_v1` | 5 | always |
| `ext_session_lock_manager_v1` | 1 | always |
| `ext_idle_notifier_v1` | 2 | always |
| `ext_output_image_capture_source_manager_v1` | 1 | always |
| `ext_image_copy_capture_manager_v1` | 1 | always |
| `ext_foreign_toplevel_list_v1` | 1 | always |
| `zwp_pointer_gestures_v1` | 3 | always |
| `zwp_text_input_manager_v3` | 2 | always |
| `zwp_input_method_manager_v2` | 1 | always |
| `zwp_virtual_keyboard_manager_v1` | 1 | always |
| `wp_single_pixel_buffer_manager_v1` | 1 | always |
| `wp_alpha_modifier_v1` | 1 | always |
| `wp_color_representation_manager_v1` | 1 | always; RGB by default; experimental YCbCr only with runtime opt-in and eligible format/modifier capability |
| `zxdg_exporter_v2` | 1 | always |
| `zxdg_importer_v2` | 1 | always |
| `zxdg_exporter_v1` | 1 | always |
| `zxdg_importer_v1` | 1 | always |
| `xdg_toplevel_drag_manager_v1` | 1 | always |
| `wp_security_context_manager_v1` | 1 | always |
| `ext_foreign_toplevel_image_capture_source_manager_v1` | 1 | always |
| `zxdg_decoration_manager_v1` | 2 | always |
| `xdg_activation_v1` | 1 | always |
| `astrea_shell_auth_manager_v1` | 1 | always |
| `astrea_shortcuts_manager_v1` | 2 | always |
| `astrea_shell_control_manager_v1` | 2 | always |
| `astrea_overview_manager_v1` | 1 | always |
| `astrea_outside_press_manager_v1` | 1 | always |
| `astrea_screen_capture_manager_v1` | 3 | authenticated native screenshot and window preview capability |
| `astrea_effects_manager_v1` | 1 | qualified native background-effect capability |
| `astrea_background_effect_coverage_manager_v1` | 5 | qualified native background-effect capability; authenticated Astrea refinement |
| `astrea_toplevel_manager_v1` | 5 | always |
| `ext_workspace_manager_v1` | 1 | always |
| `xdg_wm_base` | 7 | always |
| `xdg_wm_dialog_v1` | 1 | always |
| `xdg_toplevel_icon_manager_v1` | 1 | always |
| `wl_output` | 4 | always |
| `zxdg_output_manager_v1` | 3 | always |
| `zwlr_foreign_toplevel_manager_v1` | 3 | always; required by xdg-desktop-portal-hyprland ScreenCast; XML from `wayland-protocols-wlr` 0.3.12 |
| `zwlr_screencopy_manager_v1` | 3 | always; output/region capture, SHM and qualified DMA-BUF; XML from `wayland-protocols-wlr` 0.3.12 |
| `wl_seat` | 11 | always |
| `wp_cursor_shape_manager_v1` | 2 | cursor-shape input capability |
| `xwayland_shell_v1` | 1 | registered; visible only to the active private XWayland client |
| `wp_fifo_manager_v1` | 1 | qualified native frame-pacing capability |
| `wp_commit_timing_manager_v1` | 1 | qualified native frame-pacing capability |
| `wp_tearing_control_manager_v1` | 1 | qualified native presentation-metadata capability |
| `wp_content_type_manager_v1` | 1 | qualified native presentation-metadata capability |
| `ext_background_effect_manager_v1` | 1 | qualified native background-effect capability |
| `wp_color_manager_v1` | 3 | color capability |
| `zwp_relative_pointer_manager_v1` | 1 | relative-pointer capability |
| `zwp_pointer_constraints_v1` | 1 | pointer-constraints capability |
| `wp_pointer_warp_v1` | 1 | pointer-warp capability |
| `zwp_idle_inhibit_manager_v1` | 1 | idle-inhibit capability |
| `zwp_keyboard_shortcuts_inhibit_manager_v1` | 1 | keyboard-shortcuts-inhibit capability |
| `zwp_primary_selection_device_manager_v1` | 1 | primary-selection capability |
| `ext_data_control_manager_v1` | 1 | data-control capability |
| `astrea_clipboard_persistence_v1` | 2 | data-control capability |
| `zwp_linux_dmabuf_v1` | 6 | GPU-buffer capability |
| `wp_linux_drm_syncobj_manager_v1` | 1 | GPU + syncobj capability |
| `wl_drm` | 2 | GPU-buffer capability |

The core `wl_seat` version is upgraded to 11 by this milestone so the
implemented `wl_pointer.warp` event can be advertised. Other globals retain
their existing versions.

## Deterministic compliance evidence

- Output membership model: `compositor::tests::output_model::output_production_model_runs_10_000_operations`, fixed seed
  `0x4f55_5450_5554_3130`, exactly 10,000 operations. The adapter creates
  real server-side surfaces/output resources and calls production registration,
  reconciliation, mapping, movement, resize, and teardown paths; the
  reference side independently computes geometric overlap.
- DnD lifecycle model: `compositor::tests::data_device::dnd_production_state_seeded_model_runs_100_000_transitions`, fixed seed
  `0xdad5_0000_0042`, exactly 100,000 transitions. The adapter calls the real
  `CompositorState` drag/session/offer/source lifecycle methods; the reference
  side independently computes phases, actions, and terminal events.
- Both models are run with `--test-threads=1`; on failure they report the
  fixed seed and operation index.

## Deliberate compositor-policy choices

- The cursor-shape manager is advertised at version 2 only when
  `InputProtocolCapabilities.cursor_shape` is enabled. Typhon implements the
  pointer-device path, including enum/serial/focus validation and replacement
  with `wl_pointer.set_cursor`; tablet-tool creation is not advertised as a
  capability.
- The portal's `org.gnome.desktop.interface` cursor keys are an intentional
  compatibility namespace for GTK clients. They are not presented here as a
  standardized XDG Settings schema, and live `SettingChanged` notification
  qualification remains pending on Linux.

- The default session uses one primary output. Experimental secondary heads can be enabled at bootstrap; connector inventory and hotplug observation exist, while general live reconfiguration is incomplete. See [Architecture](../ARCHITECTURE.md#experimental-additional-outputs).
- `wl_touch` is not advertised as a seat capability. A `get_touch` request is
  therefore a required `wl_seat.missing_capability` error.
- `wl_pointer.warp` is advertised through the core seat version 11. Explicit
  compositor repositions pass through pointer-constraint authority, use
  leave/enter for focus crossings, and use `warp` only for same-focus v11+
  pointer resources; legacy resources retain their existing motion behavior.
- The v9 `wl_pointer.axis_relative_direction` binding is audited but remains
  partial because Typhon's normalized axis frame does not preserve physical
  direction metadata. The v10 repeated key state is optional and existing
  keyboard delivery remains unchanged.
- `wl_data_device_manager` is v4 when clipboard capability is enabled; v4
  only adds the manager `release` destructor, and v3 drag-and-drop remains
  part of the contract.
- `wl_compositor` v7 adds `wl_surface.get_release`. The callbacks are
  double-buffered with the attached buffer, adopted into the release registry
  when the content update is applied or discarded (never at commit time), and
  complete with the same token that completes `wl_buffer.release` or the
  explicit-sync release point. A commit carrying release callbacks without a
  non-null attached buffer raises `wl_surface.error.no_buffer`.
- `wl_shm` v3 moves pool errors to `wl_shm_pool.error`; the codes are
  numerically identical to the old `wl_shm.error` values.
- `xdg_wm_base` v7: maximized and fullscreen toplevels also carry the four
  `constrained_*` states.
- `zwlr_layer_shell_v1` v5: `set_exclusive_edge` overrides the edge deduced
  from anchors; a non-anchored edge raises `invalid_exclusive_edge` at commit.
- `wp_color_manager_v1` v3: v2+ resources get `ready2`/`preferred_changed2`
  and never see the deprecated `srgb` transfer-function name (`gamma22` is
  used); `create_windows_bt2100` raises `unsupported_feature` because the
  feature is not advertised.
- `ext_session_lock_manager_v1` v1: a lock hides every non-lock surface from
  the scene and from input at once and disables all compositor bindings
  (VT switching still works); `locked` is sent after the first frame batch
  taken after the lock is presented (or immediately with no outputs). Lock
  surfaces are full-output layer surfaces with exclusive keyboard focus. A
  dead lock client leaves the session locked until a new client locks and
  unlocks. Limitation: `locked` waits for one presented batch, not one per
  output.
- `ext_idle_notifier_v1` v2: each notification has its own timer, started at
  creation and restarted by meaningful user input. `get_idle_notification`
  objects never go idle while an effective `zwp_idle_inhibitor_v1` exists (an
  inhibitor appearing resumes them, its removal restarts their timer);
  `get_input_idle_notification` objects ignore inhibitors. Timers are
  serviced from the compositor tick and the native wake plan
  (`IdleNotification` deadline owner).
- `ext_image_copy_capture_manager_v1` v1 with output sources
  (`ext_output_image_capture_source_manager_v1`): frames share the
  wlr-screencopy pipeline (wl_shm via the private re-render capture, DMA-BUF
  blitted from the composited frame and answered on its render fence). The
  first frame of a session is copied at once, later ones wait for scene (or,
  with `paint_cursors`, pointer) damage since the session's previous copy.
  Damage is always reported as the full buffer, transform is `normal`.
  Constraints: XRGB8888/ARGB8888 for wl_shm and DMA-BUF (modifiers from the
  renderer's importable set, device = linux-dmabuf main device); re-sent on
  output resize. Output withdrawal stops sessions and fails pending frames
  with `stopped`. Cursor sessions report enter/leave/position (hotspot 0,0);
  their image session is stopped at once (cursor images are not exported).
  Toplevel sources (`ext_foreign_toplevel_image_capture_source_manager_v1`)
  render the window alone through the window-preview path, accept wl_shm
  buffers only (no DMA-BUF constraints are advertised) and follow the
  window size; capture is refused while a session lock hides content, and
  the session is stopped when the window goes away.
- `ext_foreign_toplevel_list_v1` v1 mirrors the Astrea toplevel snapshots
  (same set as `zwlr_foreign_toplevel_manager_v1`): title, app_id and an
  identifier that is unique per toplevel, shared by all clients and never
  reused. A destroyed handle is never re-announced to its client.
- `zwp_pointer_gestures_v1` v3 forwards libinput touchpad swipe, pinch and
  hold gestures to the client under the pointer (or the locked/implicit-grab
  surface, as for `wl_pointer.axis`). The recipients are fixed at `begin`, so
  a gesture ends on the surface where it began; gestures are dropped during
  drag-and-drop.
- `zwp_text_input_manager_v3` v2 text inputs follow keyboard focus (enter on
  the `wl_keyboard`-focused surface); the enabled one is the seat's active
  text input. Only one text input may be enabled at a time. Version 2
  actions and input-panel requests are accepted and ignored.
- `zwp_input_method_manager_v2` serves one input method; later ones get
  `unavailable`. Its commit applies to the active text input (the commit
  serial is not checked). The keyboard grab receives presses only while a
  text input is active, and a release always follows its press. Input popup
  surfaces take the `input_popup` role and are drawn while a text input is
  active, below its cursor rectangle (flipped above it and shifted to stay
  on the output), above windows and shell layers but below the session lock
  and drag icons. They take no pointer input; `text_input_rectangle` gives
  the cursor rectangle relative to the popup.
- `zwp_virtual_keyboard_manager_v1` keys go to the focused client with the
  seat keymap, bypassing the input-method grab; the client keymap is not
  applied and the `modifiers` request is ignored (modifiers follow the
  physical keyboard). Keys before a keymap raise `no_keymap`.
- `wp_single_pixel_buffer_manager_v1` buffers are read-only 1×1 `wl_shm`
  buffers (8-bit premultiplied ARGB8888, XRGB8888 when opaque) sharing one
  backing file per colour, so they follow the regular SHM path.
- `zxdg_exporter_v2`/`zxdg_importer_v2` (and the v1 pair for older
  portals) export a toplevel as a random 128-bit handle. An imported handle
  parents another client's toplevel (portal dialogs over the app window);
  the import gets `destroyed` when the export is withdrawn or its toplevel
  unmaps, and the children lose that parent.
- `xdg_toplevel_drag_manager_v1` moves the attached toplevel under the
  pointer (minus the attach offset, from the xdg window geometry) while its
  data source's drag is in progress. The window takes no pointer input during
  the drag, so it is never its own drop target, and stays where the drag ends.
- `wp_security_context_manager_v1` serves each committed listener on its own
  thread until `close_fd` hangs up; accepted clients carry the sandbox
  metadata. Sandboxed clients do not see privileged globals: layer shell,
  screen capture (wlr screencopy, ext image copy capture, Astrea capture),
  window lists (wlr/ext foreign toplevel, toplevel management, workspaces),
  session lock, data control, input method, virtual keyboard, the Astrea
  shell protocols, or the security context manager itself.
- The compositor keeps default buffer scale 1 and normal transform until it
  has a preference to announce. A non-default single-output scale is announced
  with `wl_surface.preferred_buffer_scale` only once per resource generation
  and only at `wl_surface` v6+; no redundant default event is sent. The
  transform preference remains normal because this milestone remains
  single-output and does not add output-orientation policy.
- Renderer/KMS orientation remains independent from the client buffer
  transform; client transform is applied in validated surface geometry and
  texture coordinates only.
- Clipboard ownership remains keyboard-focus driven. Switching focus between
  surfaces of one client does not synthesize a duplicate selection event.
- DnD action choice must be deterministic and XML-compliant; modifier policy
  is optional and will be documented only if implemented.

## Ambiguities and resolution status

| topic | local XML observation | resolution |
|---|---|---|
| `xdg-shell` source interface maximum | locked XML defines v7; Typhon advertises v7 | gate v4/v5/v7 events by bound resource version |
| output membership for hidden/unmapped surfaces | Core XML does not equate visibility and output membership | preserve one deterministic single-output policy and test enter/leave transitions |
| preferred scale/transform defaults | Core XML permits compositor preference events; defaults remain scale 1/normal transform | emit only when a non-default preference is actually announced, version-gated |
| DnD modifier policy | XML gives common guidance but leaves modifier behavior implementation-defined | deterministic bit-order action selection first; add modifier overrides only with tests/docs |
| unsolicited `xdg_wm_base.pong` | XML defines no pong error | do not invent one; track only pings emitted by Typhon |

Any unresolved request semantics encountered during later checkpoints must add
an exact XML line and a focused interoperability/reference test here before
implementation.

## Current local protocol generators

Current checkout inventory; hashes in the older audit section above remain historical.

| XML | Rust generator | Interface versions | SHA-256 |
|---|---|---|---|
| protocols/astrea-background-effect-coverage-v1.xml | src/astrea_background_effect_coverage.rs | astrea_background_effect_coverage_manager_v1 v5, astrea_background_effect_coverage_v1 v5 | `27c7b0d7f216af082d6c6110ad29fb929fd1acc854b1750fccf60dbf37e8c902` |
| protocols/astrea-clipboard-persistence-v1.xml | src/astrea_clipboard_persistence.rs | astrea_clipboard_persistence_v1 v2 | `e00905ce4126f5cc8d7cabc6245079f74c0d3ec2f5bfd6ddb6857210f1b23fa0` |
| protocols/astrea-effects-v1.xml | src/astrea_effects.rs | astrea_effects_manager_v1 v1, astrea_surface_effect_v1 v1 | `14f05ac2355d3f524134b92b1be78439819139a83365ba42820f2238bd89aa5f` |
| protocols/astrea-overview-v1.xml | src/astrea_overview.rs | astrea_overview_manager_v1 v1, astrea_overview_v1 v1 | `1d10732338d14d23a87023bc77430a22a4d3071df12c467a5a893b56984adcd5` |
| protocols/astrea-outside-press-v1.xml | src/astrea_outside_press.rs | astrea_outside_press_manager_v1 v1, astrea_outside_press_watch_v1 v1 | `5dc07ec64d5e00c2e95d51301ebdbb2495a0bd0612ca2bd6ec091601e939e112` |
| protocols/astrea-screen-capture-v1.xml | src/astrea_screen_capture.rs | astrea_screen_capture_manager_v1 v3, astrea_screen_capture_v1 v3 | `9e46cee613f68872310b29dfe0416e9af0928269ec65bec6a7858df002ee4ea4` |
| protocols/astrea-shell-auth-v1.xml | src/astrea_shell_auth.rs | astrea_shell_auth_manager_v1 v1 | `219c00763b01e48cb5f7e455aa64dfdbd358b93136e732748d801b06e11df4cb` |
| protocols/astrea-shell-control-v1.xml | src/astrea_shell_control.rs | astrea_shell_control_manager_v1 v2, astrea_native_wallpaper_v1 v2, astrea_launch_request_v1 v1 | `ee7c4d9a7ad0cdaef1976648584f1abc3d304824a9b494efc5bf21333800eb79` |
| protocols/astrea-shortcuts-v1.xml | src/astrea_shortcuts.rs | astrea_shortcuts_manager_v1 v2, astrea_shortcut_v1 v2 | `65cb7197adae5db6bf5939ec086f020b328e7dabb6fdecb630f2626d01f54c87` |
| protocols/astrea-toplevel-management-v1.xml | src/astrea_toplevel_management.rs | astrea_toplevel_manager_v1 v5, astrea_toplevel_v1 v5 | `471bb3d02e626e550326544f6dfed25151374537e4795003b3f9ff5fafa1d435` |
| protocols/wayland-drm.xml | src/wayland_drm.rs | wl_drm v2 | `75f74dafceb7f10700efa9289995a6df0b34a9b49d432df0ec41991779c3b6bb` |
